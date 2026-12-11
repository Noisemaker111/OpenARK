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

impl CullWorkspace {
    /// Pre-allocates all buffers for `max_instances` and `max_batches` (rounded up to a power of two).
    /// After construction, repeated calls to `cull_and_batch*` perform **zero heap allocations**.
    pub fn with_capacity(max_instances: usize, max_skeletal: usize, max_batches: usize) -> Self {
        let table_size = (max_batches.max(64) * 2).next_power_of_two();
        let num_chunks = max_instances.div_ceil(PARALLEL_CHUNK_SIZE).max(1);
        let mut chunk_scratch = Vec::with_capacity(num_chunks);
        for _ in 0..num_chunks {
            chunk_scratch.push(ChunkScratch {
                survivors: Vec::with_capacity(PARALLEL_CHUNK_SIZE),
                skipped_vis: 0,
                culled_frustum: 0,
                culled_hiz: 0,
            });
        }

        Self {
            indirect_commands: Vec::with_capacity(max_batches),
            batch_meta: Vec::with_capacity(max_batches),
            visible_instance_indices: Vec::with_capacity(max_instances),
            bucket_ranges: [BucketDrawRange::default(); PipelineBucket::COUNT],
            skeletal_commands: Vec::with_capacity(max_skeletal.min(1024)),
            skeletal_batch_meta: Vec::with_capacity(max_skeletal.min(1024)),
            visible_skeletal_indices: Vec::with_capacity(max_skeletal),
            stats: CullStats::default(),
            batch_table: vec![BatchMapSlot::default(); table_size],
            batch_table_mask: table_size - 1,
            generation: 1,
            accum_batches: Vec::with_capacity(max_batches),
            bucket_order: Vec::with_capacity(max_batches),
            pair_scratch: Vec::with_capacity(max_instances),
            chunk_scratch,
        }
    }

    #[inline]
    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            for slot in &mut self.batch_table {
                slot.generation = 0;
            }
            self.generation = 1;
        }
    }

    #[inline]
    fn ensure_table_capacity(&mut self, required_batches: usize) {
        if required_batches * 2 > self.batch_table.len() {
            let new_len = (required_batches * 4).next_power_of_two();
            self.batch_table.resize(new_len, BatchMapSlot::default());
            self.batch_table_mask = new_len - 1;
            self.bump_generation();
            // Re-insert active accumulated batches
            let gen = self.generation;
            let mask = self.batch_table_mask;
            for (idx, b) in self.accum_batches.iter().enumerate() {
                let mut pos = hash_key(b.key) & mask;
                while self.batch_table[pos].generation == gen {
                    pos = (pos + 1) & mask;
                }
                self.batch_table[pos] = BatchMapSlot {
                    key: b.key,
                    batch_id: idx as u32,
                    generation: gen,
                };
            }
        }
    }

    #[inline(always)]
    fn get_or_insert_batch(
        &mut self,
        key: u64,
        bucket: u8,
        lod_level: u8,
        material_handle: u32,
        mesh_handle: u32,
    ) -> u32 {
        if (self.accum_batches.len() + 1) * 2 > self.batch_table.len() {
            self.ensure_table_capacity(self.accum_batches.len() + 1);
        }
        let gen = self.generation;
        let mask = self.batch_table_mask;
        let mut pos = hash_key(key) & mask;
        loop {
            let slot = &self.batch_table[pos];
            if slot.generation != gen {
                let id = self.accum_batches.len() as u32;
                self.batch_table[pos] = BatchMapSlot {
                    key,
                    batch_id: id,
                    generation: gen,
                };
                self.accum_batches.push(BatchAccum {
                    key,
                    bucket,
                    lod_level,
                    material_handle,
                    mesh_handle,
                    count: 1,
                    write_cursor: 0,
                });
                return id;
            }
            if slot.key == key {
                let id = slot.batch_id;
                self.accum_batches[id as usize].count += 1;
                return id;
            }
            pos = (pos + 1) & mask;
        }
    }

    /// Culls & batches raw AoS `MeshInstance` + `SkeletalInstance` slices directly from the shared Scene ABI.
    /// Automatically fans out across Rayon worker threads when `instances.len() >= PARALLEL_CHUNK_SIZE`.
    pub fn cull_and_batch(
        &mut self,
        header: &SceneFrameHeader,
        meshes: &[MeshAssetDesc],
        instances: &[MeshInstance],
        skeletal: &[SkeletalInstance],
        hiz: Option<&HiZPyramid>,
    ) {
        let frustum = FrustumPlanes::from_view_proj(&header.view_proj_matrix);
        let vp = &header.view_proj_matrix;
        let cam_pos = [
            header.camera_pos_near[0],
            header.camera_pos_near[1],
            header.camera_pos_near[2],
        ];
        let focal_y = header.proj_matrix[1][1].abs().max(0.5);

        self.reset_outputs(instances.len() as u32, skeletal.len() as u32);

        if instances.len() >= PARALLEL_CHUNK_SIZE {
            let num_chunks = instances.len().div_ceil(PARALLEL_CHUNK_SIZE);
            if self.chunk_scratch.len() < num_chunks {
                self.chunk_scratch.resize_with(num_chunks, || ChunkScratch {
                    survivors: Vec::with_capacity(PARALLEL_CHUNK_SIZE),
                    skipped_vis: 0,
                    culled_frustum: 0,
                    culled_hiz: 0,
                });
            }

            self.chunk_scratch[..num_chunks]
                .par_iter_mut()
                .enumerate()
                .for_each(|(chunk_idx, scratch)| {
                    scratch.survivors.clear();
                    scratch.skipped_vis = 0;
                    scratch.culled_frustum = 0;
                    scratch.culled_hiz = 0;

                    let base = chunk_idx * PARALLEL_CHUNK_SIZE;
                    let end = (base + PARALLEL_CHUNK_SIZE).min(instances.len());
                    for (local_i, inst) in instances[base..end].iter().enumerate() {
                        if (inst.vis_mask & vis_mask::MAIN_VIEW) == 0 {
                            scratch.skipped_vis += 1;
                            continue;
                        }
                        let min = [inst.aabb_min[0], inst.aabb_min[1], inst.aabb_min[2]];
                        let max = [inst.aabb_max[0], inst.aabb_max[1], inst.aabb_max[2]];
                        if !frustum.intersects_aabb_minmax(min, max) {
                            scratch.culled_frustum += 1;
                            continue;
                        }
                        if let Some(pyramid) = hiz {
                            if pyramid.is_aabb_occluded(vp, min, max) {
                                scratch.culled_hiz += 1;
                                continue;
                            }
                        }
                        let lod = select_lod(inst.aabb_min, inst.aabb_max, cam_pos, focal_y, meshes, inst.mesh_handle);
                        let bucket = unpack_bucket(inst.lod_flags) as u8;
                        let key = pack_batch_key(bucket, lod, inst.material_handle, inst.mesh_handle);
                        scratch.survivors.push(ChunkSurvivor {
                            batch_key: key,
                            instance_idx: (base + local_i) as u32,
                        });
                    }
                });

            self.merge_chunk_survivors(num_chunks, meshes);
        } else {
            // Single-threaded fast path for small scenes (avoids thread-pool wakeup overhead).
            self.bump_generation();
            self.accum_batches.clear();
            self.pair_scratch.clear();
            for (idx, inst) in instances.iter().enumerate() {
                if (inst.vis_mask & vis_mask::MAIN_VIEW) == 0 {
                    self.stats.skipped_vis_mask += 1;
                    continue;
                }
                let min = [inst.aabb_min[0], inst.aabb_min[1], inst.aabb_min[2]];
                let max = [inst.aabb_max[0], inst.aabb_max[1], inst.aabb_max[2]];
                if !frustum.intersects_aabb_minmax(min, max) {
                    self.stats.culled_frustum += 1;
                    continue;
                }
                if let Some(pyramid) = hiz {
                    if pyramid.is_aabb_occluded(vp, min, max) {
                        self.stats.culled_hiz += 1;
                        continue;
                    }
                }
                let lod = select_lod(inst.aabb_min, inst.aabb_max, cam_pos, focal_y, meshes, inst.mesh_handle);
                let bucket = unpack_bucket(inst.lod_flags) as u8;
                let key = pack_batch_key(bucket, lod, inst.material_handle, inst.mesh_handle);
                let batch_id = self.get_or_insert_batch(key, bucket, lod, inst.material_handle, inst.mesh_handle);
                self.pair_scratch.push((batch_id, idx as u32));
            }
            self.emit_static_batches(meshes);
        }

        // Cull & batch skeletal dino instances (typically 50–1,000 dinos).
        self.cull_skeletal_instances(&frustum, vp, hiz, meshes, skeletal);
    }

    /// Ultra-fast SoA culling path for persistent worlds where bounds are stored in `CullBoundsSoA`
    /// (4.5× smaller memory footprint than AoS `MeshInstance`).
    pub fn cull_and_batch_soa(
        &mut self,
        header: &SceneFrameHeader,
        meshes: &[MeshAssetDesc],
        soa: &CullBoundsSoA,
        skeletal: &[SkeletalInstance],
        hiz: Option<&HiZPyramid>,
    ) {
        let n = soa.len();
        let frustum = FrustumPlanes::from_view_proj(&header.view_proj_matrix);
        let vp = &header.view_proj_matrix;

        self.reset_outputs(n as u32, skeletal.len() as u32);

        let num_chunks = n.div_ceil(PARALLEL_CHUNK_SIZE).max(1);
        if self.chunk_scratch.len() < num_chunks {
            self.chunk_scratch.resize_with(num_chunks, || ChunkScratch {
                survivors: Vec::with_capacity(PARALLEL_CHUNK_SIZE),
                skipped_vis: 0,
                culled_frustum: 0,
                culled_hiz: 0,
            });
        }

        let cx = &soa.cx;
        let cy = &soa.cy;
        let cz = &soa.cz;
        let ex = &soa.ex;
        let ey = &soa.ey;
        let ez = &soa.ez;
        let meta = &soa.packed_meta;

        self.chunk_scratch[..num_chunks]
            .par_iter_mut()
            .enumerate()
            .for_each(|(chunk_idx, scratch)| {
                scratch.survivors.clear();
                scratch.skipped_vis = 0;
                scratch.culled_frustum = 0;
                scratch.culled_hiz = 0;

                let base = chunk_idx * PARALLEL_CHUNK_SIZE;
                let end = (base + PARALLEL_CHUNK_SIZE).min(n);
                for i in base..end {
                    let m = meta[i];
                    if (m & 1) == 0 {
                        scratch.skipped_vis += 1;
                        continue;
                    }
                    let x = cx[i];
                    let y = cy[i];
                    let z = cz[i];
                    let hx = ex[i];
                    let hy = ey[i];
                    let hz = ez[i];
                    if !frustum.intersects_aabb_ce(x, y, z, hx, hy, hz) {
                        scratch.culled_frustum += 1;
                        continue;
                    }
                    if let Some(pyramid) = hiz {
                        let min = [x - hx, y - hy, z - hz];
                        let max = [x + hx, y + hy, z + hz];
                        if pyramid.is_aabb_occluded(vp, min, max) {
                            scratch.culled_hiz += 1;
                            continue;
                        }
                    }
                    let bucket = ((m >> 1) & 0x7) as u8;
                    let material = ((m >> 8) & 0x00FF_FFFF) as u32;
                    let mesh = (m >> 32) as u32;
                    let key = pack_batch_key(bucket, 0, material, mesh);
                    scratch.survivors.push(ChunkSurvivor {
                        batch_key: key,
                        instance_idx: i as u32,
                    });
                }
            });

        self.merge_chunk_survivors(num_chunks, meshes);
        self.cull_skeletal_instances(&frustum, vp, hiz, meshes, skeletal);
    }

    fn reset_outputs(&mut self, input_instances: u32, input_skeletal: u32) {
        self.indirect_commands.clear();
        self.batch_meta.clear();
        self.visible_instance_indices.clear();
        for (i, r) in self.bucket_ranges.iter_mut().enumerate() {
            *r = BucketDrawRange {
                bucket: i as u8,
                command_offset: 0,
                command_count: 0,
                total_instances: 0,
            };
        }
        self.skeletal_commands.clear();
        self.skeletal_batch_meta.clear();
        self.visible_skeletal_indices.clear();
        self.stats = CullStats {
            input_instances,
            input_skeletal,
            ..CullStats::default()
        };
    }

    fn merge_chunk_survivors(&mut self, num_chunks: usize, meshes: &[MeshAssetDesc]) {
        self.bump_generation();
        self.accum_batches.clear();
        self.pair_scratch.clear();

        let mut skipped_vis = 0u32;
        let mut culled_frustum = 0u32;
        let mut culled_hiz = 0u32;

        // Avoid borrowing `self.chunk_scratch` while mutating `self.batch_table` via index loop.
        for c in 0..num_chunks {
            skipped_vis += self.chunk_scratch[c].skipped_vis;
            culled_frustum += self.chunk_scratch[c].culled_frustum;
            culled_hiz += self.chunk_scratch[c].culled_hiz;
            let len = self.chunk_scratch[c].survivors.len();
            for s in 0..len {
                let surv = self.chunk_scratch[c].survivors[s];
                let key = surv.batch_key;
                let bucket = ((key >> 60) & 0x7) as u8;
                let lod = ((key >> 56) & 0xF) as u8;
                let mat = ((key >> 32) & 0x00FF_FFFF) as u32;
                let mesh = key as u32;
                let batch_id = self.get_or_insert_batch(key, bucket, lod, mat, mesh);
                self.pair_scratch.push((batch_id, surv.instance_idx));
            }
        }

        self.stats.skipped_vis_mask += skipped_vis;
        self.stats.culled_frustum += culled_frustum;
        self.stats.culled_hiz += culled_hiz;

        self.emit_static_batches(meshes);
    }

    fn emit_static_batches(&mut self, meshes: &[MeshAssetDesc]) {
        let total_visible = self.pair_scratch.len();
        self.stats.visible_instances = total_visible as u32;
        if total_visible == 0 {
            return;
        }

        // Order batches by PipelineBucket (0..PipelineBucket::COUNT) using a 6-bucket counting pass.
        let mut bucket_counts = [0u32; PipelineBucket::COUNT];
        for b in &self.accum_batches {
            let idx = (b.bucket as usize).min(PipelineBucket::COUNT - 1);
            bucket_counts[idx] += 1;
        }

        let mut bucket_offsets = [0u32; PipelineBucket::COUNT];
        let mut cmd_cursor = 0u32;
        for b in 0..PipelineBucket::COUNT {
            bucket_offsets[b] = cmd_cursor;
            self.bucket_ranges[b] = BucketDrawRange {
                bucket: b as u8,
                command_offset: cmd_cursor,
                command_count: bucket_counts[b],
                total_instances: 0,
            };
            cmd_cursor += bucket_counts[b];
        }

        self.bucket_order.clear();
        self.bucket_order.resize(self.accum_batches.len(), 0);
        let mut bucket_write = bucket_offsets;
        for (batch_id, b) in self.accum_batches.iter().enumerate() {
            let b_idx = (b.bucket as usize).min(PipelineBucket::COUNT - 1);
            let dst = bucket_write[b_idx] as usize;
            self.bucket_order[dst] = batch_id as u32;
            bucket_write[b_idx] += 1;
        }

        // Assign contiguous `first_instance` offsets and build `DrawIndexedIndirectCommand` array.
        let mut inst_cursor = 0u32;
        for &batch_id in &self.bucket_order {
            let acc = &mut self.accum_batches[batch_id as usize];
            acc.write_cursor = inst_cursor;
            let (index_count, first_index, base_vertex) = meshes
                .get(acc.mesh_handle as usize)
                .map(|m| (m.index_count, m.index_offset, m.vertex_offset))
                .unwrap_or((0, 0, 0));

            self.indirect_commands.push(DrawIndexedIndirectCommand {
                index_count,
                instance_count: acc.count,
                first_index,
                base_vertex,
                first_instance: inst_cursor,
            });
            self.batch_meta.push(DrawBatchMeta {
                bucket: acc.bucket,
                lod_level: acc.lod_level,
                material_handle: acc.material_handle,
                mesh_handle: acc.mesh_handle,
            });
            let b_idx = (acc.bucket as usize).min(PipelineBucket::COUNT - 1);
            self.bucket_ranges[b_idx].total_instances += acc.count;
            inst_cursor += acc.count;
        }

        // Scatter visible instance indices into their batch's contiguous slot (zero allocs).
        self.visible_instance_indices.resize(total_visible, 0);
        for &(batch_id, inst_idx) in &self.pair_scratch {
            let acc = &mut self.accum_batches[batch_id as usize];
            let slot = acc.write_cursor as usize;
            self.visible_instance_indices[slot] = inst_idx;
            acc.write_cursor += 1;
        }

        self.stats.indirect_batch_count = self.indirect_commands.len() as u32;
    }

    fn cull_skeletal_instances(
        &mut self,
        frustum: &FrustumPlanes,
        vp: &Mat4,
        hiz: Option<&HiZPyramid>,
        meshes: &[MeshAssetDesc],
        skeletal: &[SkeletalInstance],
    ) {
        if skeletal.is_empty() {
            return;
        }

        self.bump_generation();
        self.accum_batches.clear();
        self.pair_scratch.clear();

        for (idx, inst) in skeletal.iter().enumerate() {
            if (inst.vis_mask & vis_mask::MAIN_VIEW) == 0 {
                self.stats.skipped_vis_mask += 1;
                continue;
            }
            let min = [inst.aabb_min[0], inst.aabb_min[1], inst.aabb_min[2]];
            let max = [inst.aabb_max[0], inst.aabb_max[1], inst.aabb_max[2]];
            if !frustum.intersects_aabb_minmax(min, max) {
                self.stats.culled_frustum += 1;
                continue;
            }
            if let Some(pyramid) = hiz {
                if pyramid.is_aabb_occluded(vp, min, max) {
                    self.stats.culled_hiz += 1;
                    continue;
                }
            }
            let bucket = PipelineBucket::Skeletal as u8;
            let key = pack_batch_key(bucket, 0, inst.material_handle, inst.mesh_handle);
            let batch_id = self.get_or_insert_batch(key, bucket, 0, inst.material_handle, inst.mesh_handle);
            self.pair_scratch.push((batch_id, idx as u32));
        }

        let total_skel = self.pair_scratch.len();
        self.stats.visible_skeletal = total_skel as u32;
        if total_skel == 0 {
            return;
        }

        let mut cursor = 0u32;
        for acc in &mut self.accum_batches {
            acc.write_cursor = cursor;
            let (index_count, first_index, base_vertex) = meshes
                .get(acc.mesh_handle as usize)
                .map(|m| (m.index_count, m.index_offset, m.vertex_offset))
                .unwrap_or((0, 0, 0));

            self.skeletal_commands.push(DrawIndexedIndirectCommand {
                index_count,
                instance_count: acc.count,
                first_index,
                base_vertex,
                first_instance: cursor,
            });
            self.skeletal_batch_meta.push(DrawBatchMeta {
                bucket: PipelineBucket::Skeletal as u8,
                lod_level: 0,
                material_handle: acc.material_handle,
                mesh_handle: acc.mesh_handle,
            });
            cursor += acc.count;
        }

        self.visible_skeletal_indices.resize(total_skel, 0);
        for &(batch_id, skel_idx) in &self.pair_scratch {
            let acc = &mut self.accum_batches[batch_id as usize];
            let slot = acc.write_cursor as usize;
            self.visible_skeletal_indices[slot] = skel_idx;
            acc.write_cursor += 1;
        }

        self.stats.skeletal_batch_count = self.skeletal_commands.len() as u32;
    }
}

#[inline(always)]
fn select_lod(
    aabb_min: [f32; 4],
    aabb_max: [f32; 4],
    cam_pos: [f32; 3],
    focal_y: f32,
    meshes: &[MeshAssetDesc],
    mesh_handle: u32,
) -> u8 {
    let Some(mesh) = meshes.get(mesh_handle as usize) else {
        return 0;
    };
    if mesh.lod_count <= 1 {
        return 0;
    }
    let cx = 0.5 * (aabb_min[0] + aabb_max[0]) - cam_pos[0];
    let cy = 0.5 * (aabb_min[1] + aabb_max[1]) - cam_pos[1];
    let cz = 0.5 * (aabb_min[2] + aabb_max[2]) - cam_pos[2];
    let dist_sq = (cx * cx + cy * cy + cz * cz).max(1.0);
    let radius = aabb_min[3].max(0.25);
    let screen_size_sq = (radius * focal_y) * (radius * focal_y) / dist_sq;
    let t = mesh.lod_screen_thresholds;
    let max_lod = (mesh.lod_count - 1).min(3) as u8;
    if screen_size_sq >= t[0] * t[0] {
        0
    } else if screen_size_sq >= t[1] * t[1] {
        1.min(max_lod)
    } else if screen_size_sq >= t[2] * t[2] {
        2.min(max_lod)
    } else {
        max_lod
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::math::{mat3x4_trs, mat4_look_at_rh, mat4_mul, mat4_perspective_rh_zo};
    use crate::scene_abi::EngineFlavor;

    fn make_test_header() -> SceneFrameHeader {
        let mut h = SceneFrameHeader::new(EngineFlavor::AsaUe58, 1920, 1080);
        let eye = [0.0, 12.0, 0.0];
        let target = [0.0, 10.0, -50.0];
        let view = mat4_look_at_rh(eye, target, [0.0, 1.0, 0.0]);
        let proj = mat4_perspective_rh_zo(60.0_f32.to_radians(), 16.0 / 9.0, 0.5, 2500.0);
        h.camera_pos_near = [eye[0], eye[1], eye[2], 0.5];
        h.view_matrix = view;
        h.proj_matrix = proj;
        h.view_proj_matrix = mat4_mul(&proj, &view);
        h
    }

    fn make_test_meshes(count: usize) -> Vec<MeshAssetDesc> {
        (0..count)
            .map(|i| MeshAssetDesc {
                mesh_handle: i as u32,
                first_meshlet: (i * 8) as u32,
                meshlet_count: 8,
                index_offset: (i * 360) as u32,
                index_count: 360,
                vertex_offset: (i * 120) as i32,
                lod_count: 4,
                flags: 0,
                local_bounds_min: [-1.0, -1.0, -1.0, 0.0],
                local_bounds_max: [1.0, 1.0, 1.0, 0.0],
                lod_screen_thresholds: [0.15, 0.05, 0.015, 0.0],
            })
            .collect()
    }

    #[test]
    fn frustum_vismask_and_hiz_correctness() {
        let header = make_test_header();
        let meshes = make_test_meshes(4);
        let instances = vec![
            // 0: Inside frustum, in front
            MeshInstance::new(
                mat3x4_trs([0.0, 10.0, -30.0], 0.0, [1.0; 3]),
                [-1.0, 9.0, -31.0],
                [1.0, 11.0, -29.0],
                0,
                0,
                vis_mask::ALL_VISIBLE,
                PipelineBucket::Opaque,
            ),
            // 1: Behind camera -> frustum culled
            MeshInstance::new(
                mat3x4_trs([0.0, 10.0, 30.0], 0.0, [1.0; 3]),
                [-1.0, 9.0, 29.0],
                [1.0, 11.0, 31.0],
                0,
                0,
                vis_mask::ALL_VISIBLE,
                PipelineBucket::Opaque,
            ),
            // 2: Inside frustum, but vis_mask == 0 -> [!CanSee] instant skip
            MeshInstance::new(
                mat3x4_trs([2.0, 10.0, -25.0], 0.0, [1.0; 3]),
                [1.0, 9.0, -26.0],
                [3.0, 11.0, -24.0],
                1,
                1,
                0,
                PipelineBucket::Foliage,
            ),
            // 3: Inside frustum, far behind a near center occluder -> Hi-Z culled
            MeshInstance::new(
                mat3x4_trs([0.0, 10.0, -200.0], 0.0, [1.0; 3]),
                [-1.0, 9.0, -201.0],
                [1.0, 11.0, -199.0],
                2,
                2,
                vis_mask::ALL_VISIBLE,
                PipelineBucket::Opaque,
            ),
        ];

        // Put a solid wall in the center of the screen at depth = 0.5 (closer than z=-200 which has depth ~0.997)
        let mut hiz = HiZPyramid::new(128, 64);
        hiz.stamp_ndc_occluder(-0.6, 0.6, -0.6, 0.6, 0.5);

        let mut ws = CullWorkspace::with_capacity(64, 16, 32);
        // Without Hi-Z: instances 0 and 3 survive
        ws.cull_and_batch(&header, &meshes, &instances, &[], None);
        assert_eq!(ws.stats.visible_instances, 2);
        assert_eq!(ws.stats.skipped_vis_mask, 1);
        assert_eq!(ws.stats.culled_frustum, 1);
        assert_eq!(ws.stats.culled_hiz, 0);

        // With Hi-Z: instance 3 (behind occluder wall) is culled; instance 0 (at z=-30, depth ~0.984? wait check depth!)
        // Check depth of z=-30 with near=0.5, far=2500: z_ndc = (2500*(30 - 0.5)) / (30*(2500 - 0.5)) = 0.9835
        // So stamp occluder at depth 0.990 (behind z=-30 at 0.9835, in front of z=-200 at 0.9977)!
        let mut hiz2 = HiZPyramid::new(128, 64);
        hiz2.stamp_ndc_occluder(-0.6, 0.6, -0.6, 0.6, 0.990);
        ws.cull_and_batch(&header, &meshes, &instances, &[], Some(&hiz2));
        assert_eq!(ws.stats.visible_instances, 1);
        assert_eq!(ws.stats.culled_hiz, 1);
        assert_eq!(ws.visible_instance_indices, vec![0]);
    }

    #[test]
    fn zero_per_frame_allocations_after_warmup() {
        let header = make_test_header();
        let meshes = make_test_meshes(16);
        let instances: Vec<MeshInstance> = (0..5000)
            .map(|i| {
                let x = ((i % 100) as f32 - 50.0) * 4.0;
                let z = -20.0 - ((i / 100) as f32) * 5.0;
                let bucket = match i % 3 {
                    0 => PipelineBucket::Opaque,
                    1 => PipelineBucket::AlphaMasked,
                    _ => PipelineBucket::Foliage,
                };
                MeshInstance::new(
                    mat3x4_trs([x, 5.0, z], 0.0, [1.0; 3]),
                    [x - 1.5, 3.5, z - 1.5],
                    [x + 1.5, 6.5, z + 1.5],
                    (i % 16) as u32,
                    (i % 8) as u32,
                    vis_mask::ALL_VISIBLE,
                    bucket,
                )
            })
            .collect();

        let mut ws = CullWorkspace::with_capacity(8192, 64, 512);
        ws.cull_and_batch(&header, &meshes, &instances, &[], None);

        let caps_before = (
            ws.indirect_commands.capacity(),
            ws.batch_meta.capacity(),
            ws.visible_instance_indices.capacity(),
            ws.accum_batches.capacity(),
            ws.pair_scratch.capacity(),
        );

        for _ in 0..10 {
            ws.cull_and_batch(&header, &meshes, &instances, &[], None);
        }

        let caps_after = (
            ws.indirect_commands.capacity(),
            ws.batch_meta.capacity(),
            ws.visible_instance_indices.capacity(),
            ws.accum_batches.capacity(),
            ws.pair_scratch.capacity(),
        );
        assert_eq!(caps_before, caps_after, "steady-state frames must not reallocate");
    }

    #[test]
    fn bench_100k_instances_and_500_skeletal_dinos_under_1ms() {
        const INSTANCE_COUNT: usize = 100_000;
        const SKELETAL_COUNT: usize = 500;
        const ITERATIONS: usize = 25;

        let header = make_test_header();
        let meshes = make_test_meshes(64);

        // Realistic 360-degree ARK island distribution around the camera (radius 20..1200 m).
        let mut instances = Vec::with_capacity(INSTANCE_COUNT);
        for i in 0..INSTANCE_COUNT {
            let angle = (i as f32) * 2.399_963_2; // golden angle
            let r = 15.0 + ((i as f32) / (INSTANCE_COUNT as f32)).sqrt() * 1400.0;
            let x = r * angle.cos();
            let z = r * angle.sin();
            let y = 4.0 + ((i % 37) as f32) * 0.6;
            let bucket = match i % 5 {
                0 | 1 => PipelineBucket::Opaque,
                2 | 3 => PipelineBucket::Foliage,
                _ => PipelineBucket::AlphaMasked,
            };
            instances.push(MeshInstance::new(
                mat3x4_trs([x, y, z], angle, [1.5; 3]),
                [x - 2.0, y - 2.0, z - 2.0],
                [x + 2.0, y + 4.0, z + 2.0],
                (i % 48) as u32,
                (i % 32) as u32,
                vis_mask::ALL_VISIBLE,
                bucket,
            ));
        }

        let mut skeletal = Vec::with_capacity(SKELETAL_COUNT);
        for i in 0..SKELETAL_COUNT {
            let angle = (i as f32) * 0.47;
            let r = 20.0 + (i as f32) * 1.6;
            let x = r * angle.cos();
            let z = -r * angle.sin().abs() - 10.0; // spread in front & sides
            skeletal.push(SkeletalInstance::new(
                mat3x4_trs([x, 5.0, z], angle, [1.2; 3]),
                [x - 2.5, 3.0, z - 2.5],
                [x + 2.5, 9.0, z + 2.5],
                48 + (i % 16) as u32,
                (i % 16) as u32,
                vis_mask::ALL_VISIBLE,
                (i * 64) as u32,
                64,
            ));
        }

        // Build a real 256×128 Hi-Z pyramid with a terrain ridge occluding the lower-mid horizon.
        let mut hiz = HiZPyramid::new(256, 128);
        hiz.stamp_ndc_occluder(-0.9, 0.9, -0.5, 0.15, 0.992);

        let soa = CullBoundsSoA::from_instances(&instances);
        let mut ws = CullWorkspace::with_capacity(INSTANCE_COUNT, SKELETAL_COUNT, 4096);

        // Warmup
        for _ in 0..5 {
            ws.cull_and_batch(&header, &meshes, &instances, &skeletal, Some(&hiz));
            ws.cull_and_batch_soa(&header, &meshes, &soa, &skeletal, Some(&hiz));
        }

        // Measure direct AoS ABI path (frustum + Hi-Z + LOD + indirect batching)
        let mut aos_times_us = Vec::with_capacity(ITERATIONS);
        for _ in 0..ITERATIONS {
            let t0 = Instant::now();
            ws.cull_and_batch(&header, &meshes, &instances, &skeletal, Some(&hiz));
            aos_times_us.push(t0.elapsed().as_secs_f64() * 1e6);
        }
        aos_times_us.sort_by(|a, b| a.total_cmp(b));
        let aos_p50_us = aos_times_us[ITERATIONS / 2];
        let aos_min_us = aos_times_us[0];
        let aos_stats = ws.stats;

        // Measure compact SoA path (frustum + Hi-Z + indirect batching)
        let mut soa_times_us = Vec::with_capacity(ITERATIONS);
        for _ in 0..ITERATIONS {
            let t0 = Instant::now();
            ws.cull_and_batch_soa(&header, &meshes, &soa, &skeletal, Some(&hiz));
            soa_times_us.push(t0.elapsed().as_secs_f64() * 1e6);
        }
        soa_times_us.sort_by(|a, b| a.total_cmp(b));
        let soa_p50_us = soa_times_us[ITERATIONS / 2];
        let soa_min_us = soa_times_us[0];
        let soa_stats = ws.stats;

        eprintln!(
            "[BENCH 100k+500skel] AoS: p50={:.1} us ({:.3} ms), min={:.1} us | visible={}/{} static, {}/{} skel, hiz_culled={}, batches={} static + {} skel",
            aos_p50_us,
            aos_p50_us / 1000.0,
            aos_min_us,
            aos_stats.visible_instances,
            aos_stats.input_instances,
            aos_stats.visible_skeletal,
            aos_stats.input_skeletal,
            aos_stats.culled_hiz,
            aos_stats.indirect_batch_count,
            aos_stats.skeletal_batch_count,
        );
        eprintln!(
            "[BENCH 100k+500skel] SoA: p50={:.1} us ({:.3} ms), min={:.1} us | visible={}/{} static, {}/{} skel, hiz_culled={}, batches={} static + {} skel",
            soa_p50_us,
            soa_p50_us / 1000.0,
            soa_min_us,
            soa_stats.visible_instances,
            soa_stats.input_instances,
            soa_stats.visible_skeletal,
            soa_stats.input_skeletal,
            soa_stats.culled_hiz,
            soa_stats.indirect_batch_count,
            soa_stats.skeletal_batch_count,
        );

        assert!(aos_stats.visible_instances > 1_000);
        assert!(aos_stats.visible_skeletal > 50);
        assert!(aos_stats.culled_frustum > 50_000);
        assert!(aos_stats.indirect_batch_count > 10);

        // Enforce < 1.0 ms (1000 us) hard performance proof in release builds!
        #[cfg(not(debug_assertions))]
        {
            assert!(
                soa_p50_us < 1000.0,
                "SoA 100k+500skel cull/batch p50 {:.1} us exceeded 1000 us (1.0 ms) budget",
                soa_p50_us
            );
            assert!(
                aos_p50_us < 1000.0,
                "AoS 100k+500skel cull/batch p50 {:.1} us exceeded 1000 us (1.0 ms) budget",
                aos_p50_us
            );
        }
    }
}
