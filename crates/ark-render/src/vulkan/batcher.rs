//! Order-independent opaque pass draw coalescer and GPU auto-instancing batcher.
use super::tables::*;
use super::*;

// Per-context draw batcher (thread-local so parallel RHI contexts never contend)
// ---------------------------------------------------------------------------
#[repr(C)]
pub(super) struct UniformBufferLayout {
    pub(super) constant_buffer_size: u32,
    pub(super) resource_offset: u32,
    pub(super) resources_data: *const u8,
    pub(super) resources_num: i32,
    pub(super) resources_max: i32,
    pub(super) name: u64,
    pub(super) hash: u32,
    pub(super) computed_hash: u8,
    pub(super) _pad: [u8; 3],
}
unsafe impl Sync for UniformBufferLayout {}

const _: () = assert!(core::mem::size_of::<UniformBufferLayout>() == 40);

pub(super) const fn make_bucket_layout(cap: usize) -> UniformBufferLayout {
    UniformBufferLayout {
        constant_buffer_size: (cap * PRIM_BYTES) as u32,
        resource_offset: 0,
        resources_data: std::ptr::null(),
        resources_num: 0,
        resources_max: 0,
        name: 0,
        hash: (cap * PRIM_BYTES) as u32,
        computed_hash: 1,
        _pad: [0; 3],
    }
}

/// Static layouts for the 4 instanced bucket UBs; `FRHIUniformBuffer` stores a raw pointer
/// to its `FRHIUniformBufferLayout` at `+0x18`, so these must live at fixed addresses forever.
pub(super) static BUCKET_LAYOUTS: [UniformBufferLayout; 4] = [
    make_bucket_layout(BUCKET_CAPS[0]),
    make_bucket_layout(BUCKET_CAPS[1]),
    make_bucket_layout(BUCKET_CAPS[2]),
    make_bucket_layout(BUCKET_CAPS[3]),
];

#[derive(Clone, Copy, PartialEq, Eq, Default, Hash)]
pub(super) struct StreamState {
    pub(super) vb: usize,
    pub(super) stride: u32,
    pub(super) offset: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct DrawKey {
    pub(super) ib: usize,
    pub(super) prim_type: u32,
    pub(super) base_vtx: i32,
    pub(super) first_instance: u32,
    pub(super) num_vtx: u32,
    pub(super) start_idx: u32,
    pub(super) num_prims: u32,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct LooseParam {
    pub(super) slot: usize,
    pub(super) shader: usize,
    pub(super) buf_idx: u32,
    pub(super) base_idx: u32,
    pub(super) bytes: Vec<u8>,
}

/// Complete GPU pipeline + resource state identifying one order-independent opaque draw bucket.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct PassBucketState {
    pub(super) blend: usize,
    pub(super) blend_factor_bits: [u32; 4],
    pub(super) ds: usize,
    pub(super) stencil_ref: u32,
    pub(super) raster: usize,
    pub(super) bss: usize,
    pub(super) instanced_vs: usize,
    pub(super) vs_prim_vk: u16,
    pub(super) streams: [StreamState; 16],
    /// Sorted `(slot, fwd_shader, mapped_vk_reg, res)` bindings active for this BSS.
    pub(super) binds: Vec<(usize, usize, u32, usize)>,
    /// Sorted loose `$Globals` parameters (`RHISetShaderParameter` for VS/PS).
    pub(super) loose: Vec<LooseParam>,
    pub(super) draw_key: DrawKey,
}

impl PassBucketState {
    pub(super) fn hash_parts(
        blend: usize,
        blend_factor_bits: [u32; 4],
        ds: usize,
        stencil_ref: u32,
        raster: usize,
        bss: usize,
        streams: &[StreamState; 16],
        binds: &[(usize, usize, u32, usize)],
        loose: &[LooseParam],
        draw_key: DrawKey,
    ) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        let mut mix = |v: u64| {
            h ^= v;
            h = h.wrapping_mul(0x100000001b3);
        };
        mix(blend as u64);
        for &f in &blend_factor_bits {
            mix(f as u64);
        }
        mix(ds as u64);
        mix(stencil_ref as u64);
        mix(raster as u64);
        mix(bss as u64);
        mix(draw_key.ib as u64);
        mix(((draw_key.prim_type as u64) << 32) | (draw_key.base_vtx as u32 as u64));
        mix(((draw_key.num_vtx as u64) << 32) | (draw_key.start_idx as u64));
        mix(draw_key.num_prims as u64);
        for (i, s) in streams.iter().enumerate() {
            if s.vb != usize::MAX {
                mix(((i as u64) << 48) ^ (s.vb as u64));
                mix(((s.stride as u64) << 32) | (s.offset as u64));
            }
        }
        for &(slot, sh, reg, res) in binds {
            mix(((slot as u64) << 32) | (reg as u64));
            mix((sh as u64) ^ (res as u64).rotate_left(17));
        }
        for lp in loose {
            mix(((lp.slot as u64) << 32) | (lp.buf_idx as u64));
            mix(((lp.base_idx as u64) << 32) ^ (lp.shader as u64));
            for &b in &lp.bytes {
                mix(b as u64);
            }
        }
        h
    }

    #[inline]
    pub(super) fn matches_parts(
        &self,
        blend: usize,
        blend_factor_bits: [u32; 4],
        ds: usize,
        stencil_ref: u32,
        raster: usize,
        bss: usize,
        instanced_vs: usize,
        vs_prim_vk: u16,
        streams: &[StreamState; 16],
        binds: &[(usize, usize, u32, usize)],
        loose: &[LooseParam],
        draw_key: DrawKey,
    ) -> bool {
        self.bss == bss
            && self.draw_key == draw_key
            && self.blend == blend
            && self.blend_factor_bits == blend_factor_bits
            && self.ds == ds
            && self.stencil_ref == stencil_ref
            && self.raster == raster
            && self.instanced_vs == instanced_vs
            && self.vs_prim_vk == vs_prim_vk
            && self.streams == *streams
            && self.binds.as_slice() == binds
            && self.loose.as_slice() == loose
    }
}

pub(super) struct PassBucket {
    pub(super) state: PassBucketState,
    pub(super) ubs: Vec<usize>,
    pub(super) data: Vec<u8>,
}

pub(super) struct CtxBatcher {
    pub(super) cur_blend: usize,
    pub(super) cur_blend_factor: [f32; 4],
    pub(super) blend_opaque: bool,
    pub(super) cur_ds: usize,
    pub(super) cur_stencil_ref: u32,
    pub(super) ds_order_independent: bool,
    pub(super) cur_raster: usize,
    pub(super) cur_bss: usize,
    pub(super) cur_normal_vs: usize,
    pub(super) cur_instanced_vs: usize,
    pub(super) cur_ps: usize,
    pub(super) vs_prim_d3d: u16,
    pub(super) vs_prim_vk: u16,
    /// Deferred VS `Primitive` UB pointer not yet sent to the RHI.
    pub(super) pending_vs_prim_ub: usize,
    /// Last VS `Primitive` UB actually bound in the RHI (to avoid redundant binds).
    pub(super) bound_vs_prim_ub: usize,
    pub(super) streams: [StreamState; 16],
    /// Current non-`Primitive` shader bindings for the active BSS:
    /// `(slot_index, fwd_shader, d3d_reg) -> (mapped_vk_reg, res)`.
    pub(super) cur_binds: HashMap<(usize, usize, u32), (u32, usize)>,
    /// Current loose `$Globals` shader parameters for the active BSS.
    pub(super) cur_loose: Vec<LooseParam>,
    /// Active consecutive draw batch (used in translucent / non-order-independent passes).
    pub(super) key: Option<DrawKey>,
    pub(super) count: usize,
    pub(super) ubs: Vec<usize>,
    pub(super) data: Vec<u8>,
    /// Order-independent opaque-pass coalescing buckets (preserved in first-seen order).
    pub(super) pass_buckets: Vec<PassBucket>,
    pub(super) pass_index: HashMap<u64, Vec<usize>>,
    /// Scratch buffer for zero-alloc bucket lookup on the render thread.
    pub(super) scratch_binds: Vec<(usize, usize, u32, usize)>,
    /// Pre-created `UniformBuffer_SingleDraw` buckets (8, 32, 128, 240 instances).
    pub(super) bucket_ubs: [usize; 4],
}

impl CtxBatcher {
    pub(super) fn new() -> Self {
        CtxBatcher {
            cur_blend: 0,
            cur_blend_factor: [1.0; 4],
            blend_opaque: false,
            cur_ds: 0,
            cur_stencil_ref: 0,
            ds_order_independent: false,
            cur_raster: 0,
            cur_bss: 0,
            cur_normal_vs: 0,
            cur_instanced_vs: 0,
            cur_ps: 0,
            vs_prim_d3d: NONE,
            vs_prim_vk: NONE,
            pending_vs_prim_ub: 0,
            bound_vs_prim_ub: 0,
            streams: [StreamState { vb: usize::MAX, stride: 0, offset: 0 }; 16],
            cur_binds: HashMap::with_capacity(64),
            cur_loose: Vec::with_capacity(8),
            key: None,
            count: 0,
            ubs: Vec::with_capacity(MAX_BATCH),
            data: Vec::with_capacity(MAX_BATCH * PRIM_BYTES),
            pass_buckets: Vec::with_capacity(128),
            pass_index: HashMap::with_capacity(128),
            scratch_binds: Vec::with_capacity(32),
            bucket_ubs: [0; 4],
        }
    }

    #[inline]
    pub(super) fn can_pass_coalesce(&self) -> bool {
        self.blend_opaque && self.ds_order_independent && pass_batch_enabled()
    }

    #[inline]
    pub(super) fn has_deferred_work(&self) -> bool {
        self.count > 0
            || !self.pass_buckets.is_empty()
            || (self.pending_vs_prim_ub != 0 && self.pending_vs_prim_ub != self.bound_vs_prim_ub)
    }

    pub(super) fn record_loose_param(&mut self, slot: usize, shader: usize, buf_idx: u32, base_idx: u32, bytes: &[u8]) {
        if let Some(lp) = self.cur_loose.iter_mut().find(|p| p.slot == slot && p.shader == shader && p.buf_idx == buf_idx && p.base_idx == base_idx) {
            lp.bytes.clear();
            lp.bytes.extend_from_slice(bytes);
        } else {
            self.cur_loose.push(LooseParam { slot, shader, buf_idx, base_idx, bytes: bytes.to_vec() });
            self.cur_loose.sort_unstable_by_key(|p| (p.slot, p.shader, p.buf_idx, p.base_idx));
        }
    }

    /// Coalesces one eligible opaque draw into the matching pass bucket (creating one if new)
    /// with zero heap allocations on bucket hits. Returns the bucket index.
    pub(super) fn queue_pass_draw(&mut self, draw_key: DrawKey, ub: usize, bytes: [u8; PRIM_BYTES]) -> usize {
        self.scratch_binds.clear();
        self.scratch_binds
            .extend(self.cur_binds.iter().map(|(&(slot, sh, _), &(vk_reg, res))| (slot, sh, vk_reg, res)));
        self.scratch_binds.sort_unstable();
        let blend_bits = self.cur_blend_factor.map(f32::to_bits);
        let h = PassBucketState::hash_parts(
            self.cur_blend,
            blend_bits,
            self.cur_ds,
            self.cur_stencil_ref,
            self.cur_raster,
            self.cur_bss,
            &self.streams,
            &self.scratch_binds,
            &self.cur_loose,
            draw_key,
        );
        if let Some(indices) = self.pass_index.get(&h) {
            for &bi in indices {
                if self.pass_buckets[bi].state.matches_parts(
                    self.cur_blend,
                    blend_bits,
                    self.cur_ds,
                    self.cur_stencil_ref,
                    self.cur_raster,
                    self.cur_bss,
                    self.cur_instanced_vs,
                    self.vs_prim_vk,
                    &self.streams,
                    &self.scratch_binds,
                    &self.cur_loose,
                    draw_key,
                ) {
                    let b = &mut self.pass_buckets[bi];
                    b.ubs.push(ub);
                    b.data.extend_from_slice(&bytes);
                    return bi;
                }
            }
        }
        let state = PassBucketState {
            blend: self.cur_blend,
            blend_factor_bits: blend_bits,
            ds: self.cur_ds,
            stencil_ref: self.cur_stencil_ref,
            raster: self.cur_raster,
            bss: self.cur_bss,
            instanced_vs: self.cur_instanced_vs,
            vs_prim_vk: self.vs_prim_vk,
            streams: self.streams,
            binds: self.scratch_binds.clone(),
            loose: self.cur_loose.clone(),
            draw_key,
        };
        let bi = self.pass_buckets.len();
        let mut ubs = Vec::with_capacity(8);
        ubs.push(ub);
        let mut data = Vec::with_capacity(8 * PRIM_BYTES);
        data.extend_from_slice(&bytes);
        self.pass_buckets.push(PassBucket { state, ubs, data });
        self.pass_index.entry(h).or_default().push(bi);
        bi
    }

    pub(super) fn ensure_bucket_ub(&mut self, ctx: *mut c_void, bucket: usize) -> Option<usize> {
        if self.bucket_ubs[bucket] != 0 {
            return Some(self.bucket_ubs[bucket]);
        }
        // FVulkanCommandListContext::RHI sits at +0x08.
        let rhi_ptr = unsafe { *((ctx as *const usize).add(1)) as *mut c_void };
        if rhi_ptr.is_null() {
            return None;
        }
        let create_ub: rhi::dynamic_rhi::sig::RHICreateUniformBuffer =
            unsafe { core::mem::transmute(crate::hooks::original(DYN, rhi::dynamic_rhi::slot::RHICreateUniformBuffer)) };
        let cap_bytes = BUCKET_CAPS[bucket] * PRIM_BYTES;
        let zeros = vec![0u8; cap_bytes];
        let mut ret: usize = 0;
        unsafe {
            create_ub(
                rhi_ptr,
                &mut ret as *mut usize as *mut c_void,
                zeros.as_ptr() as *mut c_void,
                &BUCKET_LAYOUTS[bucket] as *const UniformBufferLayout as *mut c_void,
                0, // UniformBuffer_SingleDraw (BUF_Volatile -> FTempFrameAllocationBuffer)
            );
        }
        if ret != 0 {
            self.bucket_ubs[bucket] = ret;
            Some(ret)
        } else {
            None
        }
    }

    pub(super) fn upload_slice_ub(&mut self, ctx: *mut c_void, slice: &[u8], count: usize) -> Option<usize> {
        let bucket = BUCKET_CAPS.iter().position(|&c| count <= c)?;
        let ub = self.ensure_bucket_ub(ctx, bucket)?;
        let cap_bytes = BUCKET_CAPS[bucket] * PRIM_BYTES;
        let copy_bytes = count * PRIM_BYTES;
        // Check whether this is an FVulkanRealUniformBuffer (ConstantData.num == 0) or an
        // emulated FVulkanUniformBuffer (ConstantData.num == cap_bytes at +0x20).
        let const_data_ptr = unsafe { *((ub + 0x20) as *const *mut u8) };
        let const_data_num = unsafe { *((ub + 0x28) as *const i32) };
        if const_data_num as usize >= cap_bytes && !const_data_ptr.is_null() {
            unsafe { std::ptr::copy_nonoverlapping(slice.as_ptr(), const_data_ptr, copy_bytes) };
            return Some(ub);
        }
        // FVulkanRealUniformBuffer: FVulkanResourceMultiBuffer base sits at +0x40.
        // Signature verified from ShooterGame.pdb: Lock(bIsRenderThread, LockMode, Size, Offset).
        let (lock_fn, unlock_fn) = (*MULTI_LOCK.get()?)?;
        let multi = (ub + 0x40) as *mut c_void;
        let mapped = unsafe { lock_fn(multi, 1, 1 /* RLM_WriteOnly */, cap_bytes as u32, 0) };
        if mapped.is_null() {
            return None;
        }
        unsafe {
            std::ptr::copy_nonoverlapping(slice.as_ptr(), mapped as *mut u8, copy_bytes);
            unlock_fn(multi, 1);
        }
        Some(ub)
    }

    pub(super) fn upload_bucket_ub(&mut self, ctx: *mut c_void, count: usize) -> Option<usize> {
        let data_ptr = self.data.as_ptr();
        let copy_bytes = count * PRIM_BYTES;
        let slice = unsafe { std::slice::from_raw_parts(data_ptr, copy_bytes) };
        self.upload_slice_ub(ctx, slice, count)
    }

    /// Flushes all order-independent opaque pass buckets in first-seen order (preserving
    /// rough front-to-back Early-Z order), emitting one instanced draw per 240 instances.
    pub(super) fn flush_pass(&mut self, ctx: *mut c_void) {
        if self.pass_buckets.is_empty() {
            return;
        }
        let buckets = std::mem::take(&mut self.pass_buckets);
        self.pass_index.clear();

        let set_blend: rhi::command_context::sig::RHISetBlendState =
            unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetBlendState)) };
        let set_ds: rhi::command_context::sig::RHISetDepthStencilState =
            unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetDepthStencilState)) };
        let set_raster: rhi::command_context::sig::RHISetRasterizerState =
            unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetRasterizerState)) };
        let set_bss: rhi::command_context::sig::RHISetBoundShaderState =
            unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetBoundShaderState)) };
        let set_stream: rhi::command_context::sig::RHISetStreamSource =
            unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetStreamSource)) };
        let set_vs_ub: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) =
            unsafe { core::mem::transmute(crate::hooks::original(CTX, VS_UB_SLOT.load(Relaxed))) };
        let draw_fn: rhi::command_context::sig::RHIDrawIndexedPrimitive =
            unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive)) };

        let mut last_blend = 0usize;
        let mut last_blend_bits = [0u32; 4];
        let mut last_ds = 0usize;
        let mut last_stencil = 0u32;
        let mut last_raster = 0usize;
        let mut last_bss = 0usize;
        let mut last_streams = [StreamState { vb: usize::MAX, stride: 0, offset: 0 }; 16];

        for bucket in &buckets {
            let st = &bucket.state;
            if st.blend != 0 && (st.blend != last_blend || st.blend_factor_bits != last_blend_bits) {
                let factor = st.blend_factor_bits.map(f32::from_bits);
                let t0 = crate::hooks::now_ns();
                unsafe { set_blend(ctx, st.blend as *mut c_void, factor.as_ptr() as *mut c_void) };
                crate::hooks::record(CTX, rhi::command_context::slot::RHISetBlendState, t0);
                last_blend = st.blend;
                last_blend_bits = st.blend_factor_bits;
            }
            if st.ds != 0 && (st.ds != last_ds || st.stencil_ref != last_stencil) {
                let t0 = crate::hooks::now_ns();
                unsafe { set_ds(ctx, st.ds as *mut c_void, st.stencil_ref) };
                crate::hooks::record(CTX, rhi::command_context::slot::RHISetDepthStencilState, t0);
                last_ds = st.ds;
                last_stencil = st.stencil_ref;
            }
            if st.raster != 0 && st.raster != last_raster {
                let t0 = crate::hooks::now_ns();
                unsafe { set_raster(ctx, st.raster as *mut c_void) };
                crate::hooks::record(CTX, rhi::command_context::slot::RHISetRasterizerState, t0);
                last_raster = st.raster;
            }
            if st.bss != 0 && st.bss != last_bss {
                let t0 = crate::hooks::now_ns();
                unsafe { set_bss(ctx, st.bss as *mut c_void) };
                crate::hooks::record(CTX, rhi::command_context::slot::RHISetBoundShaderState, t0);
                last_bss = st.bss;
            }
            for (si, &ss) in st.streams.iter().enumerate() {
                if ss.vb != usize::MAX && ss != last_streams[si] {
                    let t0 = crate::hooks::now_ns();
                    unsafe { set_stream(ctx, si as u32, ss.vb as *mut c_void, ss.stride, ss.offset) };
                    crate::hooks::record(CTX, rhi::command_context::slot::RHISetStreamSource, t0);
                    last_streams[si] = ss;
                }
            }
            for &(slot, fwd_shader, vk_reg, res) in &st.binds {
                let t0 = crate::hooks::now_ns();
                let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) =
                    unsafe { core::mem::transmute(crate::hooks::original(CTX, slot)) };
                unsafe { f(ctx, fwd_shader as *mut c_void, vk_reg, res as *mut c_void) };
                crate::hooks::record(CTX, slot, t0);
            }
            for lp in &st.loose {
                let t0 = crate::hooks::now_ns();
                let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *const c_void) =
                    unsafe { core::mem::transmute(crate::hooks::original(CTX, lp.slot)) };
                unsafe { f(ctx, lp.shader as *mut c_void, lp.buf_idx, lp.base_idx, lp.bytes.len() as u32, lp.bytes.as_ptr() as *const c_void) };
                crate::hooks::record(CTX, lp.slot, t0);
            }

            let vs = st.instanced_vs as *mut c_void;
            let vk_slot = st.vs_prim_vk as u32;
            let key = st.draw_key;
            let total = bucket.ubs.len();
            let mut off = 0usize;
            while off < total {
                let chunk = (total - off).min(MAX_BATCH);
                if chunk == 1 {
                    let ub = bucket.ubs[off];
                    let t0 = crate::hooks::now_ns();
                    unsafe { set_vs_ub(ctx, vs, vk_slot, ub as *mut c_void) };
                    crate::hooks::record(CTX, VS_UB_SLOT.load(Relaxed), t0);
                    let t1 = crate::hooks::now_ns();
                    unsafe {
                        draw_fn(ctx, key.ib as *mut c_void, key.prim_type, key.base_vtx, key.first_instance, key.num_vtx, key.start_idx, key.num_prims, 1);
                    }
                    crate::hooks::record(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive, t1);
                } else {
                    let byte_off = off * PRIM_BYTES;
                    let byte_end = (off + chunk) * PRIM_BYTES;
                    if let Some(batch_ub) = self.upload_slice_ub(ctx, &bucket.data[byte_off..byte_end], chunk) {
                        let t0 = crate::hooks::now_ns();
                        unsafe { set_vs_ub(ctx, vs, vk_slot, batch_ub as *mut c_void) };
                        crate::hooks::record(CTX, VS_UB_SLOT.load(Relaxed), t0);
                        let t1 = crate::hooks::now_ns();
                        unsafe {
                            draw_fn(ctx, key.ib as *mut c_void, key.prim_type, key.base_vtx, key.first_instance, key.num_vtx, key.start_idx, key.num_prims, chunk as u32);
                        }
                        crate::hooks::record(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive, t1);
                        INSTANCED_BATCHES.fetch_add(1, Relaxed);
                        INSTANCED_DRAWS_SAVED.fetch_add((chunk - 1) as u64, Relaxed);
                    } else {
                        for &ub in &bucket.ubs[off..off + chunk] {
                            let t0 = crate::hooks::now_ns();
                            unsafe { set_vs_ub(ctx, vs, vk_slot, ub as *mut c_void) };
                            crate::hooks::record(CTX, VS_UB_SLOT.load(Relaxed), t0);
                            let t1 = crate::hooks::now_ns();
                            unsafe {
                                draw_fn(ctx, key.ib as *mut c_void, key.prim_type, key.base_vtx, key.first_instance, key.num_vtx, key.start_idx, key.num_prims, 1);
                            }
                            crate::hooks::record(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive, t1);
                        }
                    }
                }
                off += chunk;
            }
        }
        self.bound_vs_prim_ub = 0;
    }

    /// Re-applies the caller's latest deferred pipeline/resource state to the Vulkan RHI
    /// after `flush_pass` so any subsequent unbatched draw sees exact live state.
    pub(super) fn sync_live_state_to_rhi(&mut self, ctx: *mut c_void) {
        if self.cur_blend != 0 {
            let f: rhi::command_context::sig::RHISetBlendState =
                unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetBlendState)) };
            unsafe { f(ctx, self.cur_blend as *mut c_void, self.cur_blend_factor.as_ptr() as *mut c_void) };
        }
        if self.cur_ds != 0 {
            let f: rhi::command_context::sig::RHISetDepthStencilState =
                unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetDepthStencilState)) };
            unsafe { f(ctx, self.cur_ds as *mut c_void, self.cur_stencil_ref) };
        }
        if self.cur_raster != 0 {
            let f: rhi::command_context::sig::RHISetRasterizerState =
                unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetRasterizerState)) };
            unsafe { f(ctx, self.cur_raster as *mut c_void) };
        }
        if self.cur_bss != 0 {
            let f: rhi::command_context::sig::RHISetBoundShaderState =
                unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetBoundShaderState)) };
            unsafe { f(ctx, self.cur_bss as *mut c_void) };
            let set_stream: rhi::command_context::sig::RHISetStreamSource =
                unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetStreamSource)) };
            for (si, &ss) in self.streams.iter().enumerate() {
                if ss.vb != usize::MAX {
                    unsafe { set_stream(ctx, si as u32, ss.vb as *mut c_void, ss.stride, ss.offset) };
                }
            }
            for (&(slot, fwd_shader, _), &(vk_reg, res)) in &self.cur_binds {
                let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) =
                    unsafe { core::mem::transmute(crate::hooks::original(CTX, slot)) };
                unsafe { f(ctx, fwd_shader as *mut c_void, vk_reg, res as *mut c_void) };
            }
            for lp in &self.cur_loose {
                let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *const c_void) =
                    unsafe { core::mem::transmute(crate::hooks::original(CTX, lp.slot)) };
                unsafe { f(ctx, lp.shader as *mut c_void, lp.buf_idx, lp.base_idx, lp.bytes.len() as u32, lp.bytes.as_ptr() as *const c_void) };
            }
            self.flush_deferred_vs_ub(ctx);
        }
    }

    pub(super) fn flush(&mut self, ctx: *mut c_void) {
        let count = self.count;
        if count == 0 {
            return;
        }
        let Some(key) = self.key.take() else {
            self.count = 0;
            self.ubs.clear();
            self.data.clear();
            return;
        };
        self.count = 0;
        let set_vs_ub: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) =
            unsafe { core::mem::transmute(crate::hooks::original(CTX, VS_UB_SLOT.load(Relaxed))) };
        let draw_fn: rhi::command_context::sig::RHIDrawIndexedPrimitive =
            unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive)) };
        let vs = self.cur_instanced_vs as *mut c_void;
        let vk_slot = self.vs_prim_vk as u32;

        if count == 1 {
            let ub = self.ubs[0];
            if self.bound_vs_prim_ub != ub {
                let t0 = crate::hooks::now_ns();
                unsafe { set_vs_ub(ctx, vs, vk_slot, ub as *mut c_void) };
                crate::hooks::record(CTX, VS_UB_SLOT.load(Relaxed), t0);
                self.bound_vs_prim_ub = ub;
            }
            let t0 = crate::hooks::now_ns();
            unsafe {
                draw_fn(ctx, key.ib as *mut c_void, key.prim_type, key.base_vtx, key.first_instance, key.num_vtx, key.start_idx, key.num_prims, 1);
            }
            crate::hooks::record(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive, t0);
            self.ubs.clear();
            self.data.clear();
            return;
        }

        if let Some(batch_ub) = self.upload_bucket_ub(ctx, count) {
            let t0 = crate::hooks::now_ns();
            unsafe { set_vs_ub(ctx, vs, vk_slot, batch_ub as *mut c_void) };
            crate::hooks::record(CTX, VS_UB_SLOT.load(Relaxed), t0);
            self.bound_vs_prim_ub = 0; // force re-bind next time (same UB pointer, new temp offset)
            let t1 = crate::hooks::now_ns();
            unsafe {
                draw_fn(ctx, key.ib as *mut c_void, key.prim_type, key.base_vtx, key.first_instance, key.num_vtx, key.start_idx, key.num_prims, count as u32);
            }
            crate::hooks::record(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive, t1);
            INSTANCED_BATCHES.fetch_add(1, Relaxed);
            INSTANCED_DRAWS_SAVED.fetch_add((count - 1) as u64, Relaxed);
        } else {
            // Fallback: emit every queued draw individually if bucket upload failed.
            for &ub in &self.ubs {
                unsafe {
                    if self.bound_vs_prim_ub != ub {
                        let t0 = crate::hooks::now_ns();
                        set_vs_ub(ctx, vs, vk_slot, ub as *mut c_void);
                        crate::hooks::record(CTX, VS_UB_SLOT.load(Relaxed), t0);
                        self.bound_vs_prim_ub = ub;
                    }
                    let t1 = crate::hooks::now_ns();
                    draw_fn(ctx, key.ib as *mut c_void, key.prim_type, key.base_vtx, key.first_instance, key.num_vtx, key.start_idx, key.num_prims, 1);
                    crate::hooks::record(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive, t1);
                }
            }
        }
        self.ubs.clear();
        self.data.clear();
    }

    pub(super) fn flush_deferred_vs_ub(&mut self, ctx: *mut c_void) {
        if self.pending_vs_prim_ub != 0 && self.pending_vs_prim_ub != self.bound_vs_prim_ub && self.vs_prim_vk != NONE && self.cur_instanced_vs != 0 {
            let set_vs_ub: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) =
                unsafe { core::mem::transmute(crate::hooks::original(CTX, VS_UB_SLOT.load(Relaxed))) };
            unsafe { set_vs_ub(ctx, self.cur_instanced_vs as *mut c_void, self.vs_prim_vk as u32, self.pending_vs_prim_ub as *mut c_void) };
            self.bound_vs_prim_ub = self.pending_vs_prim_ub;
        }
    }
}

pub(super) struct ThreadBatchers {
    pub(super) by_ctx: HashMap<usize, CtxBatcher>,
    pub(super) in_flush: bool,
}

thread_local! {
    pub(super) static HAS_PENDING: Cell<bool> = const { Cell::new(false) };
    pub(super) static BATCHERS: RefCell<ThreadBatchers> = RefCell::new(ThreadBatchers {
        by_ctx: HashMap::with_capacity(4),
        in_flush: false,
    });
}

#[inline]
pub fn has_pending_batch() -> bool {
    HAS_PENDING.with(Cell::get)
}

pub fn flush_current_thread() {
    HAS_PENDING.with(|c| c.set(false));
    BATCHERS.with(|cell| {
        let mut tb = cell.borrow_mut();
        if tb.in_flush {
            return;
        }
        tb.in_flush = true;
        for (&ctx_addr, b) in tb.by_ctx.iter_mut() {
            let ctx = ctx_addr as *mut c_void;
            let had_pass = !b.pass_buckets.is_empty();
            if had_pass {
                b.flush_pass(ctx);
            }
            if b.count > 0 {
                b.flush(ctx);
            }
            if had_pass {
                b.sync_live_state_to_rhi(ctx);
            } else {
                b.flush_deferred_vs_ub(ctx);
            }
            // Any non-tracked RHI call (e.g. SetRenderTargets, DrawPrimitiveUP, Clear)
            // may reset bindings or streams internally.
            b.cur_binds.clear();
            b.cur_loose.clear();
            b.streams.fill(StreamState { vb: usize::MAX, stride: 0, offset: 0 });
            b.cur_bss = 0;
            b.pending_vs_prim_ub = 0;
            b.bound_vs_prim_ub = 0;
        }
        tb.in_flush = false;
    });
}

pub(super) fn recompute_has_pending(tb: &ThreadBatchers) {
    let any = tb.by_ctx.values().any(CtxBatcher::has_deferred_work);
    HAS_PENDING.with(|c| c.set(any));
}

pub(super) static VS_UB_SLOT: AtomicUsize = AtomicUsize::new(0);
pub(super) static VS_PARAM_SLOT: AtomicUsize = AtomicUsize::new(0);
pub(super) static PS_PARAM_SLOT: AtomicUsize = AtomicUsize::new(0);


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_independent_opaque_pass_coalesces_interleaved_structures() {
        // Simulate Unreal's front-to-back distance-sorted draw list interleaving walls,
        // floors, and painted walls across an opaque pass.
        let mut b = CtxBatcher::new();
        b.blend_opaque = true;
        b.ds_order_independent = true;
        b.cur_blend = 0x1000;
        b.cur_ds = 0x2000;
        b.cur_raster = 0x3000;
        b.cur_bss = 0x4000;
        b.cur_instanced_vs = 0x5000;
        b.vs_prim_vk = 1;

        let wall_key = DrawKey { ib: 0xAA, prim_type: 0, base_vtx: 0, first_instance: 0, num_vtx: 24, start_idx: 0, num_prims: 12 };
        let floor_key = DrawKey { ib: 0xBB, prim_type: 0, base_vtx: 0, first_instance: 0, num_vtx: 24, start_idx: 0, num_prims: 12 };

        // Interleave 50 walls + 50 floors + 10 red-painted walls:
        // Consecutive-only batching would emit 110 draws (0 saved);
        // Order-independent pass coalescing collapses all 110 draws into 3 buckets!
        for i in 0..50usize {
            let mut w = [0u8; PRIM_BYTES];
            w[0] = i as u8;
            b.streams[0] = StreamState { vb: 0x111, stride: 32, offset: 0 };
            b.cur_binds.clear();
            b.cur_binds.insert((10, 0x5000, 0), (0, 0x9001));
            b.cur_loose.clear();
            b.queue_pass_draw(wall_key, 0x10000 + i, w);

            let mut f = [0u8; PRIM_BYTES];
            f[0] = (100 + i) as u8;
            b.streams[0] = StreamState { vb: 0x222, stride: 32, offset: 0 };
            b.cur_binds.clear();
            b.cur_binds.insert((10, 0x5000, 0), (0, 0x9002));
            b.cur_loose.clear();
            b.queue_pass_draw(floor_key, 0x20000 + i, f);
        }
        for i in 0..10usize {
            let mut p = [0u8; PRIM_BYTES];
            p[0] = (200 + i) as u8;
            b.streams[0] = StreamState { vb: 0x111, stride: 32, offset: 0 };
            b.cur_binds.clear();
            b.cur_binds.insert((10, 0x5000, 0), (0, 0x9001));
            b.cur_loose.clear();
            b.record_loose_param(71, 0x6000, 0, 0, &[255, 0, 0, 255]);
            b.queue_pass_draw(wall_key, 0x30000 + i, p);
        }

        assert_eq!(b.pass_buckets.len(), 3);
        assert_eq!(b.pass_buckets[0].ubs.len(), 50); // 50 walls -> 1 draw
        assert_eq!(b.pass_buckets[1].ubs.len(), 50); // 50 floors -> 1 draw
        assert_eq!(b.pass_buckets[2].ubs.len(), 10); // 10 painted walls -> 1 draw
        assert_eq!(b.pass_buckets[0].data.len(), 50 * PRIM_BYTES);
    }

}
