//! Runs the game on the Vulkan renderer Unreal already linked into ShooterGame.exe
//! (`FVulkanDynamicRHI`, chosen by the `-vulkan` launch option) with the game's own
//! cooked D3D11 shaders, plus automatic GPU instancing for repeated static meshes (bases).
//!
//! Four things this layer does, all driven from the PDB at load:
//! - Sets the shader platform back to `SP_PCD3D_SM5` after `FVulkanDynamicRHI::Init` so
//!   the engine loads the cooked D3D11 shaders ARK shipped.
//! - Converts each `RHICreate*Shader` call (`dxbc::unreal::convert`: DXBC -> SPIR-V plus
//!   `FVulkanShaderHeader`), widening 17-vec4 (272-byte `Primitive`) Vertex Shader uniform
//!   buffers to 240 instances indexed by `gl_InstanceIndex * 17 + reg`.
//! - Rewrites bind indices on `RHISetShader*` from D3D registers (t#, s#, u#, b#) to the
//!   Vulkan renderer's per-shader lists using a wait-free lookup table.
//! - Batches consecutive single-instance `RHIDrawIndexedPrimitive` calls on the same
//!   pipeline, mesh, and non-Primitive bindings that differ only in their VS `Primitive`
//!   uniform buffer into a single instanced draw (up to 240 instances per draw), uploading
//!   packed `Primitive` matrices through the renderer's own `FTempFrameAllocationBuffer`.
use crate::rhi;
use crate::rhi_table::Swapped;
use core::ffi::c_void;
use dxbc::spirv::{MAX_INSTANCES_PER_BATCH, PRIMITIVE_UB_VEC4S};
use dxbc::unreal::{NONE, Remap};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Mutex, OnceLock};

const DYN: usize = 0;
const CTX: usize = 1;

const PRIM_BYTES: usize = (PRIMITIVE_UB_VEC4S as usize) * 16; // 272 bytes
const MAX_BATCH: usize = MAX_INSTANCES_PER_BATCH as usize; // 240 instances (65,280 B <= 64 KB)
const BUCKET_CAPS: [usize; 4] = [8, 32, 128, MAX_BATCH];

// ---------------------------------------------------------------------------
// Wait-free open-addressing lookup tables (shaders, bound shader states, Primitive UBs)
// ---------------------------------------------------------------------------
const REMAP_SLOTS: usize = 1 << 16;
const REMAP_MASK: usize = REMAP_SLOTS - 1;

struct RemapSlot {
    shader: AtomicUsize,
    remap: AtomicPtr<Remap>,
}

struct RemapTable {
    slots: Box<[RemapSlot]>,
    write_lock: Mutex<()>,
}

impl RemapTable {
    fn new() -> Self {
        let slots: Vec<RemapSlot> = (0..REMAP_SLOTS)
            .map(|_| RemapSlot { shader: AtomicUsize::new(0), remap: AtomicPtr::new(std::ptr::null_mut()) })
            .collect();
        RemapTable { slots: slots.into_boxed_slice(), write_lock: Mutex::new(()) }
    }

    #[inline]
    fn hash(shader: usize) -> usize {
        ((shader >> 4).wrapping_mul(0x9e3779b97f4a7c15) >> 48) as usize
    }

    fn insert(&self, shader: usize, remap: Remap) {
        let _g = self.write_lock.lock().unwrap();
        let boxed = Box::into_raw(Box::new(remap));
        let h = Self::hash(shader);
        for step in 0..64 {
            let slot = &self.slots[(h + step) & REMAP_MASK];
            let cur = slot.shader.load(Relaxed);
            if cur == 0 {
                slot.remap.store(boxed, Release);
                slot.shader.store(shader, Release);
                return;
            }
            if cur == shader {
                slot.remap.store(boxed, Release);
                return;
            }
        }
        unsafe { drop(Box::from_raw(boxed)) };
    }

    #[inline]
    fn get(&self, shader: usize) -> Option<&Remap> {
        let h = Self::hash(shader);
        for step in 0..64 {
            let slot = &self.slots[(h + step) & REMAP_MASK];
            let cur = slot.shader.load(Acquire);
            if cur == 0 {
                return None;
            }
            if cur == shader {
                let ptr = slot.remap.load(Acquire);
                return if ptr.is_null() { None } else { Some(unsafe { &*ptr }) };
            }
        }
        None
    }
}

/// Maps `FRHIBoundShaderState*` -> normal VS, optional instanced VS, PS, and Primitive UB slots.
#[derive(Clone, Copy)]
struct BssShaders {
    normal_vs: usize,
    instanced_vs: usize,
    ps: usize,
    prim_d3d: u16,
    prim_vk: u16,
}

const BSS_SLOTS: usize = 1 << 15;
const BSS_MASK: usize = BSS_SLOTS - 1;

struct BssSlot {
    bss: AtomicUsize,
    val: AtomicPtr<BssShaders>,
}

struct BssTable {
    slots: Box<[BssSlot]>,
    write_lock: Mutex<()>,
}

impl BssTable {
    fn new() -> Self {
        let slots: Vec<BssSlot> = (0..BSS_SLOTS)
            .map(|_| BssSlot { bss: AtomicUsize::new(0), val: AtomicPtr::new(std::ptr::null_mut()) })
            .collect();
        BssTable { slots: slots.into_boxed_slice(), write_lock: Mutex::new(()) }
    }

    #[inline]
    fn hash(k: usize) -> usize {
        ((k >> 4).wrapping_mul(0x9e3779b97f4a7c15) >> 49) as usize
    }

    fn insert(&self, bss: usize, info: BssShaders) {
        let _g = self.write_lock.lock().unwrap();
        let boxed = Box::into_raw(Box::new(info));
        let h = Self::hash(bss);
        for step in 0..64 {
            let slot = &self.slots[(h + step) & BSS_MASK];
            let cur = slot.bss.load(Relaxed);
            if cur == 0 {
                slot.val.store(boxed, Release);
                slot.bss.store(bss, Release);
                return;
            }
            if cur == bss {
                slot.val.store(boxed, Release);
                return;
            }
        }
        unsafe { drop(Box::from_raw(boxed)) };
    }

    #[inline]
    fn get(&self, bss: usize) -> Option<BssShaders> {
        let h = Self::hash(bss);
        for step in 0..64 {
            let slot = &self.slots[(h + step) & BSS_MASK];
            let cur = slot.bss.load(Acquire);
            if cur == 0 {
                return None;
            }
            if cur == bss {
                let ptr = slot.val.load(Acquire);
                return if ptr.is_null() { None } else { Some(unsafe { *ptr }) };
            }
        }
        None
    }
}

/// Captures the CPU bytes of 272-byte resource-free `FRHIUniformBuffer`s (`Primitive`)
/// when created, since `FVulkanRealUniformBuffer` uploads directly to GPU memory.
const PRIM_CACHE_SLOTS: usize = 1 << 16;
const PRIM_CACHE_MASK: usize = PRIM_CACHE_SLOTS - 1;

struct PrimSlot {
    ub: AtomicUsize,
    bytes: AtomicPtr<[u8; PRIM_BYTES]>,
}

struct PrimitiveCache {
    slots: Box<[PrimSlot]>,
    write_lock: Mutex<()>,
}

impl PrimitiveCache {
    fn new() -> Self {
        let slots: Vec<PrimSlot> = (0..PRIM_CACHE_SLOTS)
            .map(|_| PrimSlot { ub: AtomicUsize::new(0), bytes: AtomicPtr::new(std::ptr::null_mut()) })
            .collect();
        PrimitiveCache { slots: slots.into_boxed_slice(), write_lock: Mutex::new(()) }
    }

    #[inline]
    fn hash(ub: usize) -> usize {
        ((ub >> 4).wrapping_mul(0x9e3779b97f4a7c15) >> 48) as usize
    }

    fn insert(&self, ub: usize, data: [u8; PRIM_BYTES]) {
        let _g = self.write_lock.lock().unwrap();
        let h = Self::hash(ub);
        for step in 0..32 {
            let slot = &self.slots[(h + step) & PRIM_CACHE_MASK];
            let cur = slot.ub.load(Relaxed);
            if cur == 0 {
                let boxed = Box::into_raw(Box::new(data));
                slot.bytes.store(boxed, Release);
                slot.ub.store(ub, Release);
                return;
            }
            if cur == ub {
                let boxed = Box::into_raw(Box::new(data));
                slot.bytes.store(boxed, Release);
                return;
            }
        }
        // Evict home slot on saturation (pointer reuse from destroyed scene primitives).
        let slot = &self.slots[h & PRIM_CACHE_MASK];
        let boxed = Box::into_raw(Box::new(data));
        slot.bytes.store(boxed, Release);
        slot.ub.store(ub, Release);
    }

    #[inline]
    fn get(&self, ub: usize) -> Option<&[u8; PRIM_BYTES]> {
        let h = Self::hash(ub);
        for step in 0..32 {
            let slot = &self.slots[(h + step) & PRIM_CACHE_MASK];
            let cur = slot.ub.load(Acquire);
            if cur == 0 {
                return None;
            }
            if cur == ub {
                let ptr = slot.bytes.load(Acquire);
                return if ptr.is_null() { None } else { Some(unsafe { &*ptr }) };
            }
        }
        None
    }

    #[inline]
    fn invalidate(&self, ub: usize) {
        let h = Self::hash(ub);
        for step in 0..32 {
            let slot = &self.slots[(h + step) & PRIM_CACHE_MASK];
            let cur = slot.ub.load(Acquire);
            if cur == 0 {
                return;
            }
            if cur == ub {
                slot.bytes.store(std::ptr::null_mut(), Release);
                return;
            }
        }
    }
}

static REMAPS: OnceLock<RemapTable> = OnceLock::new();
static BSS_MAP: OnceLock<BssTable> = OnceLock::new();
static PRIM_CACHE: OnceLock<PrimitiveCache> = OnceLock::new();
static VS_RAW_BYTES: OnceLock<Mutex<HashMap<usize, (Box<[u8]>, u64)>>> = OnceLock::new();
static INSTANCED_VS_CACHE: OnceLock<Mutex<HashMap<usize, Option<(usize, u16, u16)>>>> = OnceLock::new();
static PLATFORM: OnceLock<(usize, usize)> = OnceLock::new();
static INSTANCING_ENABLED: OnceLock<bool> = OnceLock::new();
static PASS_BATCH_ENABLED: OnceLock<bool> = OnceLock::new();

type MultiBufLock = unsafe extern "system" fn(*mut c_void, u8, i32, u32, u32) -> *mut c_void;
type MultiBufUnlock = unsafe extern "system" fn(*mut c_void, u8);
static MULTI_LOCK: OnceLock<Option<(MultiBufLock, MultiBufUnlock)>> = OnceLock::new();

static INSTANCED_BATCHES: AtomicU64 = AtomicU64::new(0);
static INSTANCED_DRAWS_SAVED: AtomicU64 = AtomicU64::new(0);

pub fn instancing_stats() -> (u64, u64) {
    (INSTANCED_BATCHES.load(Relaxed), INSTANCED_DRAWS_SAVED.load(Relaxed))
}

fn remaps() -> &'static RemapTable {
    REMAPS.get_or_init(RemapTable::new)
}
fn bss_map() -> &'static BssTable {
    BSS_MAP.get_or_init(BssTable::new)
}
fn prim_cache() -> &'static PrimitiveCache {
    PRIM_CACHE.get_or_init(PrimitiveCache::new)
}
fn vs_raw_bytes() -> &'static Mutex<HashMap<usize, (Box<[u8]>, u64)>> {
    VS_RAW_BYTES.get_or_init(|| Mutex::new(HashMap::with_capacity(1024)))
}
fn instanced_vs_cache() -> &'static Mutex<HashMap<usize, Option<(usize, u16, u16)>>> {
    INSTANCED_VS_CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(512)))
}
fn instancing_enabled() -> bool {
    *INSTANCING_ENABLED.get_or_init(|| !crate::has_switch("-noarkinstancing"))
}
fn pass_batch_enabled() -> bool {
    *PASS_BATCH_ENABLED.get_or_init(|| instancing_enabled() && !crate::has_switch("-noarkpassbatch"))
}

/// Returns true if every color attachment in `FVulkanBlendState` has `blendEnable == 0`.
/// Layout verified from ShooterGame.pdb: `BlendStates[8]` (`VkPipelineColorBlendAttachmentState`,
/// 32 bytes each, `blendEnable: u32` at `+0x00`) sits at `+0x18`.
unsafe fn blend_is_opaque(bs: *mut c_void) -> bool {
    if bs.is_null() {
        return false;
    }
    let base = bs as usize + 0x18;
    for i in 0..8 {
        if unsafe { *((base + i * 32) as *const u32) } != 0 {
            return false;
        }
    }
    true
}

/// Returns true if `FVulkanDepthStencilState` is order-independent for opaque geometry:
/// depth test & depth write enabled, and either stencil test disabled or both faces use
/// `VK_COMPARE_OP_ALWAYS (7)` (constant stencil mask writes like lighting channels).
/// Layout verified from ShooterGame.pdb: `VkPipelineDepthStencilStateCreateInfo` sits at `+0x28`:
/// `depthTestEnable` (+0x14), `depthWriteEnable` (+0x18), `stencilTestEnable` (+0x24),
/// `front.compareOp` (+0x28+0x0c = +0x34), `back.compareOp` (+0x44+0x0c = +0x50).
unsafe fn depth_stencil_is_order_independent(ds: *mut c_void) -> bool {
    if ds.is_null() {
        return false;
    }
    let ci = ds as usize + 0x28;
    let depth_test = unsafe { *((ci + 0x14) as *const u32) };
    let depth_write = unsafe { *((ci + 0x18) as *const u32) };
    if depth_test == 0 || depth_write == 0 {
        return false;
    }
    let stencil_test = unsafe { *((ci + 0x24) as *const u32) };
    if stencil_test == 0 {
        return true;
    }
    let front_cmp = unsafe { *((ci + 0x34) as *const u32) };
    let back_cmp = unsafe { *((ci + 0x50) as *const u32) };
    front_cmp == 7 && back_cmp == 7
}

/// Returns true if `FVulkanVertexDeclaration` contains any per-instance vertex element
/// (`FVertexElement::bUseInstanceIndex != 0`), such as foliage or particle vertex factories.
/// Layout verified from ShooterGame.pdb: `Elements` (`TArray<FVertexElement, TFixedAllocator<16>>`)
/// sits at `+0x18`, 16 inline 8-byte `FVertexElement`s followed by `ArrayNum: i32` at `+0x98`.
unsafe fn vdecl_is_instanced(vdecl: *mut c_void) -> bool {
    if vdecl.is_null() {
        return true;
    }
    let base = vdecl as usize;
    let num = unsafe { *((base + 0x98) as *const i32) };
    if !(0..=16).contains(&num) {
        return true;
    }
    for i in 0..(num as usize) {
        let use_inst = unsafe { *((base + 0x18 + i * 8 + 6) as *const u16) };
        if use_inst != 0 {
            return true;
        }
    }
    false
}

/// Lazily creates an auto-instanced companion `FRHIVertexShader` for a non-instanced VS.
fn get_or_create_instanced_vs(rhi: *mut c_void, normal_vs: usize) -> Option<(usize, u16, u16)> {
    let mut cache = instanced_vs_cache().lock().unwrap();
    if let Some(&entry) = cache.get(&normal_vs) {
        return entry;
    }
    let raw = vs_raw_bytes().lock().unwrap().get(&normal_vs).cloned();
    let Some((bytes, hash)) = raw else {
        cache.insert(normal_vs, None);
        return None;
    };
    let conv = match std::panic::catch_unwind(|| dxbc::unreal::convert_instanced(&bytes, &format!("{hash:016x}_inst"))).unwrap_or_else(|_| Err("panic".into())) {
        Ok(c) => c,
        Err(_) => {
            cache.insert(normal_vs, None);
            return None;
        }
    };
    let prim_d3d = conv.remap.instanced_prim_d3d;
    if prim_d3d == NONE {
        cache.insert(normal_vs, None);
        return None;
    }
    let prim_vk = conv.remap.uniform_buffer.get(prim_d3d as usize).copied().unwrap_or(NONE);
    if prim_vk == NONE {
        cache.insert(normal_vs, None);
        return None;
    }
    let create_vs: Create = unsafe { core::mem::transmute(crate::hooks::original(DYN, rhi::dynamic_rhi::slot::RHICreateVertexShader)) };
    let mut tmp = ByteArray { data: conv.code.as_ptr(), num: conv.code.len() as i32, max: conv.code.len() as i32 };
    let mut ret: usize = 0;
    unsafe { create_vs(rhi, &mut ret as *mut usize as *mut c_void, &mut tmp as *mut ByteArray as *mut c_void) };
    if ret == 0 {
        cache.insert(normal_vs, None);
        return None;
    }
    remaps().insert(ret, conv.remap);
    let res = Some((ret, prim_d3d, prim_vk));
    cache.insert(normal_vs, res);
    res
}

// ---------------------------------------------------------------------------
// Per-context draw batcher (thread-local so parallel RHI contexts never contend)
// ---------------------------------------------------------------------------
#[repr(C)]
struct UniformBufferLayout {
    constant_buffer_size: u32,
    resource_offset: u32,
    resources_data: *const u8,
    resources_num: i32,
    resources_max: i32,
    name: u64,
    hash: u32,
    computed_hash: u8,
    _pad: [u8; 3],
}
unsafe impl Sync for UniformBufferLayout {}

const _: () = assert!(core::mem::size_of::<UniformBufferLayout>() == 40);

const fn make_bucket_layout(cap: usize) -> UniformBufferLayout {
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
static BUCKET_LAYOUTS: [UniformBufferLayout; 4] = [
    make_bucket_layout(BUCKET_CAPS[0]),
    make_bucket_layout(BUCKET_CAPS[1]),
    make_bucket_layout(BUCKET_CAPS[2]),
    make_bucket_layout(BUCKET_CAPS[3]),
];

#[derive(Clone, Copy, PartialEq, Eq, Default, Hash)]
struct StreamState {
    vb: usize,
    stride: u32,
    offset: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct DrawKey {
    ib: usize,
    prim_type: u32,
    base_vtx: i32,
    first_instance: u32,
    num_vtx: u32,
    start_idx: u32,
    num_prims: u32,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct LooseParam {
    slot: usize,
    shader: usize,
    buf_idx: u32,
    base_idx: u32,
    bytes: Vec<u8>,
}

/// Complete GPU pipeline + resource state identifying one order-independent opaque draw bucket.
#[derive(Clone, PartialEq, Eq)]
struct PassBucketState {
    blend: usize,
    blend_factor_bits: [u32; 4],
    ds: usize,
    stencil_ref: u32,
    raster: usize,
    bss: usize,
    instanced_vs: usize,
    vs_prim_vk: u16,
    streams: [StreamState; 16],
    /// Sorted `(slot, fwd_shader, mapped_vk_reg, res)` bindings active for this BSS.
    binds: Vec<(usize, usize, u32, usize)>,
    /// Sorted loose `$Globals` parameters (`RHISetShaderParameter` for VS/PS).
    loose: Vec<LooseParam>,
    draw_key: DrawKey,
}

impl PassBucketState {
    fn hash_parts(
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
    fn matches_parts(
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

struct PassBucket {
    state: PassBucketState,
    ubs: Vec<usize>,
    data: Vec<u8>,
}

struct CtxBatcher {
    cur_blend: usize,
    cur_blend_factor: [f32; 4],
    blend_opaque: bool,
    cur_ds: usize,
    cur_stencil_ref: u32,
    ds_order_independent: bool,
    cur_raster: usize,
    cur_bss: usize,
    cur_normal_vs: usize,
    cur_instanced_vs: usize,
    cur_ps: usize,
    vs_prim_d3d: u16,
    vs_prim_vk: u16,
    /// Deferred VS `Primitive` UB pointer not yet sent to the RHI.
    pending_vs_prim_ub: usize,
    /// Last VS `Primitive` UB actually bound in the RHI (to avoid redundant binds).
    bound_vs_prim_ub: usize,
    streams: [StreamState; 16],
    /// Current non-`Primitive` shader bindings for the active BSS:
    /// `(slot_index, fwd_shader, d3d_reg) -> (mapped_vk_reg, res)`.
    cur_binds: HashMap<(usize, usize, u32), (u32, usize)>,
    /// Current loose `$Globals` shader parameters for the active BSS.
    cur_loose: Vec<LooseParam>,
    /// Active consecutive draw batch (used in translucent / non-order-independent passes).
    key: Option<DrawKey>,
    count: usize,
    ubs: Vec<usize>,
    data: Vec<u8>,
    /// Order-independent opaque-pass coalescing buckets (preserved in first-seen order).
    pass_buckets: Vec<PassBucket>,
    pass_index: HashMap<u64, Vec<usize>>,
    /// Scratch buffer for zero-alloc bucket lookup on the render thread.
    scratch_binds: Vec<(usize, usize, u32, usize)>,
    /// Pre-created `UniformBuffer_SingleDraw` buckets (8, 32, 128, 240 instances).
    bucket_ubs: [usize; 4],
}

impl CtxBatcher {
    fn new() -> Self {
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
    fn can_pass_coalesce(&self) -> bool {
        self.blend_opaque && self.ds_order_independent && pass_batch_enabled()
    }

    #[inline]
    fn has_deferred_work(&self) -> bool {
        self.count > 0
            || !self.pass_buckets.is_empty()
            || (self.pending_vs_prim_ub != 0 && self.pending_vs_prim_ub != self.bound_vs_prim_ub)
    }

    fn record_loose_param(&mut self, slot: usize, shader: usize, buf_idx: u32, base_idx: u32, bytes: &[u8]) {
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
    fn queue_pass_draw(&mut self, draw_key: DrawKey, ub: usize, bytes: [u8; PRIM_BYTES]) -> usize {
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

    fn ensure_bucket_ub(&mut self, ctx: *mut c_void, bucket: usize) -> Option<usize> {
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

    fn upload_slice_ub(&mut self, ctx: *mut c_void, slice: &[u8], count: usize) -> Option<usize> {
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

    fn upload_bucket_ub(&mut self, ctx: *mut c_void, count: usize) -> Option<usize> {
        let data_ptr = self.data.as_ptr();
        let copy_bytes = count * PRIM_BYTES;
        let slice = unsafe { std::slice::from_raw_parts(data_ptr, copy_bytes) };
        self.upload_slice_ub(ctx, slice, count)
    }

    /// Flushes all order-independent opaque pass buckets in first-seen order (preserving
    /// rough front-to-back Early-Z order), emitting one instanced draw per 240 instances.
    fn flush_pass(&mut self, ctx: *mut c_void) {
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
    fn sync_live_state_to_rhi(&mut self, ctx: *mut c_void) {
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

    fn flush(&mut self, ctx: *mut c_void) {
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

    fn flush_deferred_vs_ub(&mut self, ctx: *mut c_void) {
        if self.pending_vs_prim_ub != 0 && self.pending_vs_prim_ub != self.bound_vs_prim_ub && self.vs_prim_vk != NONE && self.cur_instanced_vs != 0 {
            let set_vs_ub: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) =
                unsafe { core::mem::transmute(crate::hooks::original(CTX, VS_UB_SLOT.load(Relaxed))) };
            unsafe { set_vs_ub(ctx, self.cur_instanced_vs as *mut c_void, self.vs_prim_vk as u32, self.pending_vs_prim_ub as *mut c_void) };
            self.bound_vs_prim_ub = self.pending_vs_prim_ub;
        }
    }
}

struct ThreadBatchers {
    by_ctx: HashMap<usize, CtxBatcher>,
    in_flush: bool,
}

thread_local! {
    static HAS_PENDING: Cell<bool> = const { Cell::new(false) };
    static BATCHERS: RefCell<ThreadBatchers> = RefCell::new(ThreadBatchers {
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

fn recompute_has_pending(tb: &ThreadBatchers) {
    let any = tb.by_ctx.values().any(CtxBatcher::has_deferred_work);
    HAS_PENDING.with(|c| c.set(any));
}

static VS_UB_SLOT: AtomicUsize = AtomicUsize::new(0);
static VS_PARAM_SLOT: AtomicUsize = AtomicUsize::new(0);
static PS_PARAM_SLOT: AtomicUsize = AtomicUsize::new(0);

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------
pub fn requested() -> bool {
    crate::has_switch("-vulkan")
}

/// Makes a static vtable writable and hands it to `hooks::install` as a swapped table:
/// `original` is a copy of the game's methods, `table` the vtable itself.
unsafe fn in_place(vt: usize, len: usize) -> Option<Swapped> {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    let mut old = 0;
    if unsafe { VirtualProtect(vt as *const c_void, len * 8, PAGE_READWRITE, &mut old) } == 0 {
        return None;
    }
    let table: &'static mut [usize] = unsafe { std::slice::from_raw_parts_mut(vt as *mut usize, len) };
    let original: &'static [usize] = Box::leak(table.to_vec().into_boxed_slice());
    Some(Swapped { original, table })
}

pub fn install() {
    if !crate::in_shootergame() {
        crate::log("vulkan: not inside ShooterGame.exe, nothing patched");
        return;
    }
    let Some(s) = crate::symbols() else { return };
    let base = crate::exe_base();
    let at = |name: &str| s.rva(name).map(|r| base + r as usize);
    let (Some(dyn_vt), Some(ctx_vt), Some(max_platform), Some(per_level)) = (
        at("??_7FVulkanDynamicRHI@@6B@"),
        at("??_7FVulkanCommandListContext@@6B@"),
        at("?GMaxRHIShaderPlatform@@3W4EShaderPlatform@@A"),
        at("?GShaderPlatformForFeatureLevel@@3PAW4EShaderPlatform@@A"),
    ) else {
        crate::log("vulkan: symbols missing");
        return;
    };
    let lock_pair = match (
        at("?Lock@FVulkanResourceMultiBuffer@@QEAAPEAX_NW4EResourceLockMode@@II@Z"),
        at("?Unlock@FVulkanResourceMultiBuffer@@QEAAX_N@Z"),
    ) {
        (Some(l), Some(u)) => unsafe { Some((core::mem::transmute::<usize, MultiBufLock>(l), core::mem::transmute::<usize, MultiBufUnlock>(u))) },
        _ => None,
    };
    MULTI_LOCK.set(lock_pair).ok();
    PLATFORM.set((max_platform, per_level)).ok();
    let (Some(d), Some(c)) = (unsafe { in_place(dyn_vt, rhi::dynamic_rhi::SLOTS) }, unsafe { in_place(ctx_vt, rhi::command_context::SLOTS) })
    else {
        crate::log("vulkan: vtables not writable");
        return;
    };
    // Profiling wrappers on every slot first, then ours on the slots that need changes.
    let (dt, ct) = (d.table.as_mut_ptr(), c.table.as_mut_ptr());
    crate::hooks::install(d, c);
    let dt = unsafe { std::slice::from_raw_parts_mut(dt, rhi::dynamic_rhi::SLOTS) };
    let ct = unsafe { std::slice::from_raw_parts_mut(ct, rhi::command_context::SLOTS) };
    dt[rhi::dynamic_rhi::slot::Init] = init as rhi::dynamic_rhi::sig::Init as usize;
    dt[rhi::dynamic_rhi::slot::RHICreateUniformBuffer] = create_uniform_buffer as rhi::dynamic_rhi::sig::RHICreateUniformBuffer as usize;
    dt[rhi::dynamic_rhi::slot::RHICreateBoundShaderState] = create_bound_shader_state as rhi::dynamic_rhi::sig::RHICreateBoundShaderState as usize;
    let mut n = 3;
    for slot in rhi::dynamic_rhi::TABLE.iter() {
        let create: Option<usize> = match slot.name {
            "RHICreatePixelShader" => Some(create::<{ rhi::dynamic_rhi::slot::RHICreatePixelShader }> as Create as usize),
            "RHICreatePixelShader_2" => Some(create::<{ rhi::dynamic_rhi::slot::RHICreatePixelShader_2 }> as Create as usize),
            "RHICreateVertexShader" => Some(create::<{ rhi::dynamic_rhi::slot::RHICreateVertexShader }> as Create as usize),
            "RHICreateVertexShader_2" => Some(create::<{ rhi::dynamic_rhi::slot::RHICreateVertexShader_2 }> as Create as usize),
            "RHICreateGeometryShader" => Some(create::<{ rhi::dynamic_rhi::slot::RHICreateGeometryShader }> as Create as usize),
            "RHICreateGeometryShader_2" => Some(create::<{ rhi::dynamic_rhi::slot::RHICreateGeometryShader_2 }> as Create as usize),
            "RHICreateComputeShader" => Some(create::<{ rhi::dynamic_rhi::slot::RHICreateComputeShader }> as Create as usize),
            "RHICreateComputeShader_2" => Some(create::<{ rhi::dynamic_rhi::slot::RHICreateComputeShader_2 }> as Create as usize),
            _ => None,
        };
        if let Some(f) = create {
            dt[slot.index] = f;
            n += 1;
        }
    }
    for slot in rhi::command_context::TABLE.iter() {
        let kind = if slot.name.starts_with("RHISetShaderTexture") || slot.name.starts_with("RHISetShaderResourceViewParameter") {
            Kind::Srv
        } else if slot.name.starts_with("RHISetShaderSampler") {
            Kind::Sampler
        } else if slot.name.starts_with("RHISetShaderUniformBuffer") {
            if slot.signature.contains("FRHIVertexShader*") {
                VS_UB_SLOT.store(slot.index, Relaxed);
            }
            Kind::UniformBuffer
        } else if slot.name.starts_with("RHISetUAVParameter") {
            Kind::Uav
        } else if slot.name.starts_with("RHISetShaderParameter") && slot.signature.contains("FRHIVertexShader*") {
            VS_PARAM_SLOT.store(slot.index, Relaxed);
            continue;
        } else if slot.name.starts_with("RHISetShaderParameter") && slot.signature.contains("FRHIPixelShader*") {
            PS_PARAM_SLOT.store(slot.index, Relaxed);
            continue;
        } else {
            continue;
        };
        if slot.index >= BINDERS.len() {
            crate::log(&format!("vulkan: {} at slot {} has no binder", slot.name, slot.index));
            continue;
        }
        ct[slot.index] = if slot.signature.ends_with("FRHIUnorderedAccessView*, U32)") {
            bind_uav_count as rhi::command_context::sig::RHISetUAVParameter as usize
        } else {
            BINDERS[slot.index] as usize
        };
        BIND_KIND[slot.index].store(kind as u8, Relaxed);
        n += 1;
    }
    if instancing_enabled() && VS_UB_SLOT.load(Relaxed) != 0 {
        ct[rhi::command_context::slot::RHISetBlendState] = set_blend_state as rhi::command_context::sig::RHISetBlendState as usize;
        ct[rhi::command_context::slot::RHISetDepthStencilState] = set_depth_stencil_state as rhi::command_context::sig::RHISetDepthStencilState as usize;
        ct[rhi::command_context::slot::RHISetRasterizerState] = set_rasterizer_state as rhi::command_context::sig::RHISetRasterizerState as usize;
        ct[rhi::command_context::slot::RHISetBoundShaderState] = set_bound_shader_state as rhi::command_context::sig::RHISetBoundShaderState as usize;
        ct[rhi::command_context::slot::RHISetStreamSource] = set_stream_source as rhi::command_context::sig::RHISetStreamSource as usize;
        ct[rhi::command_context::slot::RHIDrawIndexedPrimitive] = draw_indexed_primitive as rhi::command_context::sig::RHIDrawIndexedPrimitive as usize;
        n += 6;
        let param_slot = VS_PARAM_SLOT.load(Relaxed);
        if param_slot != 0 {
            ct[param_slot] = set_vs_shader_parameter as unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *const c_void) as usize;
            n += 1;
        }
        let ps_param_slot = PS_PARAM_SLOT.load(Relaxed);
        if ps_param_slot != 0 {
            ct[ps_param_slot] = set_ps_shader_parameter as unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *const c_void) as usize;
            n += 1;
        }
    }
    // TrueSky's shipped Windows plugin (`TrueSkyPluginRender_MD.dll`) is D3D11-only and
    // calls GetNativeResource() expecting ID3D11Texture2D* (crashing Vulkan and flushing the
    // RHI thread every frame). Disable its D3D11 interface cleanly under `-vulkan`.
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let patch_bytes = |sym: &str, bytes: &[u8]| {
        if let Some(addr) = at(sym) {
            let mut old = 0u32;
            if unsafe { VirtualProtect(addr as *const c_void, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) } != 0 {
                unsafe {
                    core::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
                    let mut _ign = 0u32;
                    VirtualProtect(addr as *const c_void, bytes.len(), old, &mut _ign);
                    FlushInstructionCache(GetCurrentProcess(), addr as *const c_void, bytes.len());
                }
            }
        }
    };
    patch_bytes("?InitRenderingInterface@FTrueSkyPlugin@@QEAA_NXZ", &[0x30, 0xc0, 0xc3]); // xor al,al; ret
    patch_bytes("?RenderFrame@FTrueSkyPlugin@@QEAAXAEAVFPostOpaqueRenderParameters@@@Z", &[0xc3]);
    patch_bytes("?RenderOverlays@FTrueSkyPlugin@@QEAAXAEAVFPostOpaqueRenderParameters@@@Z", &[0xc3]);

    crate::log(&format!(
        "vulkan: renderer methods patched ({n} slots changed, all {} timed, auto-instancing={}, pass-coalesce={}, multi-buf={})",
        rhi::dynamic_rhi::SLOTS + rhi::command_context::SLOTS,
        instancing_enabled() && VS_UB_SLOT.load(Relaxed) != 0,
        pass_batch_enabled(),
        lock_pair.is_some(),
    ));
}

unsafe extern "system" fn init(this: *mut c_void) {
    let f: rhi::dynamic_rhi::sig::Init = unsafe { core::mem::transmute(crate::hooks::original(DYN, rhi::dynamic_rhi::slot::Init)) };
    unsafe { f(this) };
    // SP_PCD3D_SM5 = 0; feature level SM5 = 3.
    if let Some(&(max, per_level)) = PLATFORM.get() {
        unsafe {
            let before = *(max as *const i32);
            *(max as *mut i32) = 0;
            *(per_level as *mut i32).add(3) = 0;
            crate::log(&format!("vulkan: renderer up; shader platform {before} -> 0 (PCD3D_SM5)"));
        }
    }
}

unsafe extern "system" fn create_uniform_buffer(
    this: *mut c_void,
    ret: *mut c_void,
    contents: *mut c_void,
    layout: *mut c_void,
    usage: i32,
) -> *mut c_void {
    let f: rhi::dynamic_rhi::sig::RHICreateUniformBuffer =
        unsafe { core::mem::transmute(crate::hooks::original(DYN, rhi::dynamic_rhi::slot::RHICreateUniformBuffer)) };
    let r = unsafe { f(this, ret, contents, layout, usage) };
    if instancing_enabled() && !layout.is_null() {
        let ub = unsafe { *(ret as *const usize) };
        if ub != 0 {
            let lay = unsafe { &*(layout as *const UniformBufferLayout) };
            if !contents.is_null() && lay.constant_buffer_size == PRIM_BYTES as u32 && lay.resources_num == 0 {
                let mut buf = [0u8; PRIM_BYTES];
                unsafe { std::ptr::copy_nonoverlapping(contents as *const u8, buf.as_mut_ptr(), PRIM_BYTES) };
                prim_cache().insert(ub, buf);
            } else {
                prim_cache().invalidate(ub);
            }
        }
    }
    r
}

unsafe extern "system" fn create_bound_shader_state(
    this: *mut c_void,
    ret: *mut c_void,
    vdecl: *mut c_void,
    vs: *mut c_void,
    hs: *mut c_void,
    ds: *mut c_void,
    ps: *mut c_void,
    gs: *mut c_void,
) -> *mut c_void {
    let f: rhi::dynamic_rhi::sig::RHICreateBoundShaderState =
        unsafe { core::mem::transmute(crate::hooks::original(DYN, rhi::dynamic_rhi::slot::RHICreateBoundShaderState)) };
    let eligible = instancing_enabled()
        && !vs.is_null()
        && hs.is_null()
        && ds.is_null()
        && gs.is_null()
        && !unsafe { vdecl_is_instanced(vdecl) };
    let inst = if eligible { get_or_create_instanced_vs(this, vs as usize) } else { None };
    let actual_vs = inst.map(|(ivs, _, _)| ivs as *mut c_void).unwrap_or(vs);
    let r = unsafe { f(this, ret, vdecl, actual_vs, hs, ds, ps, gs) };
    if instancing_enabled() {
        let bss = unsafe { *(ret as *const usize) };
        if bss != 0 {
            let (instanced_vs, prim_d3d, prim_vk) = inst.unwrap_or((0, NONE, NONE));
            bss_map().insert(bss, BssShaders { normal_vs: vs as usize, instanced_vs, ps: ps as usize, prim_d3d, prim_vk });
        }
    }
    r
}

type Create = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void;

#[repr(C)]
struct ByteArray {
    data: *const u8,
    num: i32,
    max: i32,
}

unsafe extern "system" fn create<const SLOT: usize>(this: *mut c_void, ret: *mut c_void, code: *mut c_void) -> *mut c_void {
    let f: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
        unsafe { core::mem::transmute(crate::hooks::original(DYN, SLOT)) };
    let arr = unsafe { &*(code as *const ByteArray) };
    let bytes = unsafe { std::slice::from_raw_parts(arr.data, arr.num.max(0) as usize) };
    let hash = dxbc::unreal::parse_d3d11(bytes).map(|c| dxbc::hash(c.dxbc)).unwrap_or(0);
    match std::panic::catch_unwind(|| dxbc::unreal::convert(bytes, &format!("{hash:016x}"))).unwrap_or_else(|_| Err("panic".into())) {
        Ok(conv) => {
            let mut tmp = ByteArray { data: conv.code.as_ptr(), num: conv.code.len() as i32, max: conv.code.len() as i32 };
            let r = unsafe { f(this, ret, &mut tmp as *mut ByteArray as *mut c_void) };
            let shader = unsafe { *(ret as *const usize) };
            if shader != 0 {
                remaps().insert(shader, conv.remap);
                if instancing_enabled()
                    && (SLOT == rhi::dynamic_rhi::slot::RHICreateVertexShader || SLOT == rhi::dynamic_rhi::slot::RHICreateVertexShader_2)
                {
                    vs_raw_bytes().lock().unwrap().insert(shader, (bytes.to_vec().into_boxed_slice(), hash));
                }
            }
            r
        }
        Err(e) => {
            crate::log(&format!("vulkan: shader {hash:016x} not converted: {e}"));
            unsafe { f(this, ret, code) }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Kind {
    None,
    Srv,
    Sampler,
    Uav,
    UniformBuffer,
}

static BIND_KIND: [AtomicU8; 128] = [const { AtomicU8::new(0) }; 128];

fn index(shader: *mut c_void, kind: Kind, i: u32) -> Option<u32> {
    let Some(r) = remaps().get(shader as usize) else { return Some(i) };
    let v = match kind {
        Kind::Srv => r.srv.get(i as usize),
        Kind::Sampler => r.sampler.get(i as usize),
        Kind::Uav => r.uav.get(i as usize),
        Kind::UniformBuffer => r.uniform_buffer.get(i as usize),
        Kind::None => return Some(i),
    };
    v.copied().filter(|&x| x != NONE).map(u32::from)
}

unsafe extern "system" fn set_blend_state(this: *mut c_void, bs: *mut c_void, factor_ptr: *mut c_void) {
    let opaque = unsafe { blend_is_opaque(bs) };
    let factor = if factor_ptr.is_null() { [1.0; 4] } else { unsafe { *(factor_ptr as *const [f32; 4]) } };
    let deferred = BATCHERS.with(|cell| {
        let mut tb = cell.borrow_mut();
        let b = tb.by_ctx.entry(this as usize).or_insert_with(CtxBatcher::new);
        let unchanged = b.cur_blend == bs as usize && b.cur_blend_factor.map(f32::to_bits) == factor.map(f32::to_bits);
        if b.count > 0 && unchanged {
            return true;
        }
        if b.count > 0 {
            b.flush(this);
        }
        if !opaque && !b.pass_buckets.is_empty() {
            b.flush_pass(this);
            b.cur_blend = bs as usize;
            b.cur_blend_factor = factor;
            b.blend_opaque = false;
            b.sync_live_state_to_rhi(this);
            recompute_has_pending(&tb);
            return true; // sync_live_state_to_rhi already emitted set_blend_state
        }
        b.cur_blend = bs as usize;
        b.cur_blend_factor = factor;
        b.blend_opaque = opaque;
        if !b.pass_buckets.is_empty() {
            return true;
        }
        recompute_has_pending(&tb);
        false
    });
    if deferred {
        return;
    }
    let t0 = crate::hooks::now_ns();
    let f: rhi::command_context::sig::RHISetBlendState =
        unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetBlendState)) };
    unsafe { f(this, bs, factor_ptr) };
    crate::hooks::record(CTX, rhi::command_context::slot::RHISetBlendState, t0);
}

unsafe extern "system" fn set_depth_stencil_state(this: *mut c_void, ds: *mut c_void, stencil_ref: u32) {
    let oi = unsafe { depth_stencil_is_order_independent(ds) };
    let deferred = BATCHERS.with(|cell| {
        let mut tb = cell.borrow_mut();
        let b = tb.by_ctx.entry(this as usize).or_insert_with(CtxBatcher::new);
        let unchanged = b.cur_ds == ds as usize && b.cur_stencil_ref == stencil_ref;
        if b.count > 0 && unchanged {
            return true;
        }
        if b.count > 0 {
            b.flush(this);
        }
        if !oi && !b.pass_buckets.is_empty() {
            b.flush_pass(this);
            b.cur_ds = ds as usize;
            b.cur_stencil_ref = stencil_ref;
            b.ds_order_independent = false;
            b.sync_live_state_to_rhi(this);
            recompute_has_pending(&tb);
            return true;
        }
        b.cur_ds = ds as usize;
        b.cur_stencil_ref = stencil_ref;
        b.ds_order_independent = oi;
        if !b.pass_buckets.is_empty() {
            return true;
        }
        recompute_has_pending(&tb);
        false
    });
    if deferred {
        return;
    }
    let t0 = crate::hooks::now_ns();
    let f: rhi::command_context::sig::RHISetDepthStencilState =
        unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetDepthStencilState)) };
    unsafe { f(this, ds, stencil_ref) };
    crate::hooks::record(CTX, rhi::command_context::slot::RHISetDepthStencilState, t0);
}

unsafe extern "system" fn set_rasterizer_state(this: *mut c_void, rs: *mut c_void) {
    let deferred = BATCHERS.with(|cell| {
        let mut tb = cell.borrow_mut();
        let b = tb.by_ctx.entry(this as usize).or_insert_with(CtxBatcher::new);
        if b.count > 0 && b.cur_raster == rs as usize {
            return true;
        }
        if b.count > 0 {
            b.flush(this);
        }
        b.cur_raster = rs as usize;
        if !b.pass_buckets.is_empty() {
            return true;
        }
        recompute_has_pending(&tb);
        false
    });
    if deferred {
        return;
    }
    let t0 = crate::hooks::now_ns();
    let f: rhi::command_context::sig::RHISetRasterizerState =
        unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetRasterizerState)) };
    unsafe { f(this, rs) };
    crate::hooks::record(CTX, rhi::command_context::slot::RHISetRasterizerState, t0);
}

unsafe extern "system" fn set_bound_shader_state(this: *mut c_void, bss: *mut c_void) {
    let info = bss_map().get(bss as usize).unwrap_or(BssShaders {
        normal_vs: 0,
        instanced_vs: 0,
        ps: 0,
        prim_d3d: NONE,
        prim_vk: NONE,
    });
    let unchanged = BATCHERS.with(|cell| {
        let mut tb = cell.borrow_mut();
        let b = tb.by_ctx.entry(this as usize).or_insert_with(CtxBatcher::new);
        if (b.count > 0 || !b.pass_buckets.is_empty()) && b.cur_bss == bss as usize && b.cur_bss != 0 {
            return true;
        }
        if b.count > 0 {
            b.flush(this);
        }
        b.cur_bss = bss as usize;
        b.cur_normal_vs = info.normal_vs;
        b.cur_instanced_vs = info.instanced_vs;
        b.cur_ps = info.ps;
        b.vs_prim_d3d = info.prim_d3d;
        b.vs_prim_vk = info.prim_vk;
        b.pending_vs_prim_ub = 0;
        b.bound_vs_prim_ub = 0;
        b.cur_binds.clear();
        b.cur_loose.clear();
        if !b.pass_buckets.is_empty() {
            return true;
        }
        recompute_has_pending(&tb);
        false
    });
    if unchanged {
        return;
    }
    let t0 = crate::hooks::now_ns();
    let f: rhi::command_context::sig::RHISetBoundShaderState =
        unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetBoundShaderState)) };
    unsafe { f(this, bss) };
    crate::hooks::record(CTX, rhi::command_context::slot::RHISetBoundShaderState, t0);
}

unsafe extern "system" fn set_stream_source(this: *mut c_void, stream_idx: u32, vb: *mut c_void, stride: u32, offset: u32) {
    let next = StreamState { vb: vb as usize, stride, offset };
    let unchanged = BATCHERS.with(|cell| {
        let mut tb = cell.borrow_mut();
        let b = tb.by_ctx.entry(this as usize).or_insert_with(CtxBatcher::new);
        let idx = stream_idx as usize;
        if b.count > 0 && idx < b.streams.len() && b.streams[idx] == next {
            return true;
        }
        let mut flushed = false;
        if b.count > 0 {
            b.flush(this);
            flushed = true;
        }
        if idx < b.streams.len() {
            b.streams[idx] = next;
        }
        if !b.pass_buckets.is_empty() {
            return true;
        }
        if flushed {
            recompute_has_pending(&tb);
        }
        false
    });
    if unchanged {
        return;
    }
    let t0 = crate::hooks::now_ns();
    let f: rhi::command_context::sig::RHISetStreamSource =
        unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetStreamSource)) };
    unsafe { f(this, stream_idx, vb, stride, offset) };
    crate::hooks::record(CTX, rhi::command_context::slot::RHISetStreamSource, t0);
}

unsafe extern "system" fn bind<const SLOT: usize>(this: *mut c_void, shader: *mut c_void, i: u32, res: *mut c_void) {
    let kind = match BIND_KIND[SLOT].load(Relaxed) {
        1 => Kind::Srv,
        2 => Kind::Sampler,
        3 => Kind::Uav,
        4 => Kind::UniformBuffer,
        _ => Kind::None,
    };
    let Some(mapped) = index(shader, kind, i) else { return };

    let mut actual_shader = shader;
    if instancing_enabled() {
        enum Action {
            Defer,
            Forward(*mut c_void),
        }
        let action = BATCHERS.with(|cell| {
            let mut tb = cell.borrow_mut();
            let b = tb.by_ctx.entry(this as usize).or_insert_with(CtxBatcher::new);
            let fwd_shader = if shader as usize == b.cur_normal_vs && b.cur_instanced_vs != 0 {
                b.cur_instanced_vs as *mut c_void
            } else {
                shader
            };
            // Defer VS `Primitive` uniform buffer binds so draws pack into one UB.
            if kind == Kind::UniformBuffer
                && shader as usize == b.cur_normal_vs
                && b.cur_instanced_vs != 0
                && b.vs_prim_d3d != NONE
                && i == b.vs_prim_d3d as u32
            {
                b.pending_vs_prim_ub = res as usize;
                HAS_PENDING.with(|c| c.set(true));
                return Action::Defer;
            }
            // In an active opaque pass, record the bind without touching Vulkan!
            let bkey = (SLOT, fwd_shader as usize, i);
            if !b.pass_buckets.is_empty() {
                b.cur_binds.insert(bkey, (mapped, res as usize));
                return Action::Defer;
            }
            // Consecutive-only path: skip redundant identical re-binds while a batch is open.
            let mut flushed = false;
            if b.count > 0 {
                if b.cur_binds.get(&bkey).map(|&(_, r)| r) == Some(res as usize) {
                    return Action::Defer;
                }
                b.flush(this);
                flushed = true;
            }
            b.cur_binds.insert(bkey, (mapped, res as usize));
            if flushed {
                recompute_has_pending(&tb);
            }
            Action::Forward(fwd_shader)
        });
        match action {
            Action::Defer => return,
            Action::Forward(s) => actual_shader = s,
        }
    }

    let t0 = crate::hooks::now_ns();
    let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) = unsafe { core::mem::transmute(crate::hooks::original(CTX, SLOT)) };
    unsafe { f(this, actual_shader, mapped, res) }
    crate::hooks::record(CTX, SLOT, t0);
}

unsafe fn set_loose_shader_parameter(
    this: *mut c_void,
    slot: usize,
    shader: *mut c_void,
    buf_idx: u32,
    base_idx: u32,
    num_bytes: u32,
    new_val: *const c_void,
    is_vs: bool,
) {
    let bytes = if new_val.is_null() || num_bytes == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(new_val as *const u8, num_bytes as usize) }
    };
    enum Action {
        Defer,
        Forward(*mut c_void),
    }
    let action = BATCHERS.with(|cell| {
        let mut tb = cell.borrow_mut();
        let b = tb.by_ctx.entry(this as usize).or_insert_with(CtxBatcher::new);
        let actual_shader = if is_vs && shader as usize == b.cur_normal_vs && b.cur_instanced_vs != 0 {
            b.cur_instanced_vs as *mut c_void
        } else {
            shader
        };
        if !b.pass_buckets.is_empty() {
            b.record_loose_param(slot, actual_shader as usize, buf_idx, base_idx, bytes);
            return Action::Defer;
        }
        let mut flushed = false;
        if b.count > 0 {
            // Skip flushing if exact same loose parameter value is already active.
            let same = b.cur_loose.iter().any(|p| {
                p.slot == slot && p.shader == actual_shader as usize && p.buf_idx == buf_idx && p.base_idx == base_idx && p.bytes == bytes
            });
            if same {
                return Action::Defer;
            }
            b.flush(this);
            flushed = true;
        }
        b.record_loose_param(slot, actual_shader as usize, buf_idx, base_idx, bytes);
        if flushed {
            recompute_has_pending(&tb);
        }
        Action::Forward(actual_shader)
    });
    let actual_shader = match action {
        Action::Defer => return,
        Action::Forward(s) => s,
    };
    let t0 = crate::hooks::now_ns();
    let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32, *const c_void) =
        unsafe { core::mem::transmute(crate::hooks::original(CTX, slot)) };
    unsafe { f(this, actual_shader, buf_idx, base_idx, num_bytes, new_val) };
    crate::hooks::record(CTX, slot, t0);
}

unsafe extern "system" fn set_vs_shader_parameter(
    this: *mut c_void,
    shader: *mut c_void,
    buf_idx: u32,
    base_idx: u32,
    num_bytes: u32,
    new_val: *const c_void,
) {
    unsafe { set_loose_shader_parameter(this, VS_PARAM_SLOT.load(Relaxed), shader, buf_idx, base_idx, num_bytes, new_val, true) }
}

unsafe extern "system" fn set_ps_shader_parameter(
    this: *mut c_void,
    shader: *mut c_void,
    buf_idx: u32,
    base_idx: u32,
    num_bytes: u32,
    new_val: *const c_void,
) {
    unsafe { set_loose_shader_parameter(this, PS_PARAM_SLOT.load(Relaxed), shader, buf_idx, base_idx, num_bytes, new_val, false) }
}

unsafe extern "system" fn bind_uav_count(this: *mut c_void, shader: *mut c_void, i: u32, uav: *mut c_void, count: u32) {
    let Some(i) = index(shader, Kind::Uav, i) else { return };
    if has_pending_batch() {
        flush_current_thread();
    }
    let f: rhi::command_context::sig::RHISetUAVParameter =
        unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetUAVParameter)) };
    unsafe { f(this, shader, i, uav, count) }
}

unsafe extern "system" fn draw_indexed_primitive(
    this: *mut c_void,
    ib: *mut c_void,
    prim_type: u32,
    base_vtx: i32,
    first_instance: u32,
    num_vtx: u32,
    start_idx: u32,
    num_prims: u32,
    num_instances: u32,
) {
    let key = DrawKey { ib: ib as usize, prim_type, base_vtx, first_instance, num_vtx, start_idx, num_prims };
    let handled = BATCHERS.with(|cell| {
        let mut tb = cell.borrow_mut();
        let b = tb.by_ctx.entry(this as usize).or_insert_with(CtxBatcher::new);
        let prim_bytes = if first_instance == 0
            && num_instances <= 1
            && b.cur_instanced_vs != 0
            && b.vs_prim_d3d != NONE
            && b.vs_prim_vk != NONE
            && b.pending_vs_prim_ub != 0
        {
            prim_cache().get(b.pending_vs_prim_ub).copied()
        } else {
            None
        };
        let Some(bytes) = prim_bytes else {
            let had_pass = !b.pass_buckets.is_empty();
            if had_pass {
                b.flush_pass(this);
            }
            if b.count > 0 {
                b.flush(this);
            }
            if had_pass {
                b.sync_live_state_to_rhi(this);
            } else {
                b.flush_deferred_vs_ub(this);
            }
            recompute_has_pending(&tb);
            return false;
        };
        if b.can_pass_coalesce() {
            if b.count > 0 {
                b.flush(this);
            }
            b.queue_pass_draw(key, b.pending_vs_prim_ub, bytes);
            HAS_PENDING.with(|c| c.set(true));
            return true;
        }
        if b.count > 0 && (b.key != Some(key) || b.count >= MAX_BATCH) {
            b.flush(this);
        }
        if b.count == 0 {
            b.key = Some(key);
            b.ubs.clear();
            b.data.clear();
        }
        b.ubs.push(b.pending_vs_prim_ub);
        b.data.extend_from_slice(&bytes);
        b.count += 1;
        HAS_PENDING.with(|c| c.set(true));
        true
    });
    if handled {
        return;
    }
    let t0 = crate::hooks::now_ns();
    let f: rhi::command_context::sig::RHIDrawIndexedPrimitive =
        unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive)) };
    unsafe { f(this, ib, prim_type, base_vtx, first_instance, num_vtx, start_idx, num_prims, num_instances) };
    crate::hooks::record(CTX, rhi::command_context::slot::RHIDrawIndexedPrimitive, t0);
}

type Bind = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void);

/// `bind::<N>` for the first 128 context slots (the bind methods sit at 7..72), so a
/// slot's own number picks its original.
const BINDERS: [Bind; 128] = seq_macro::seq!(N in 0..128 { [#(bind::<N>,)*] });

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_layouts_match_pdb_layout_and_hash() {
        assert_eq!(std::mem::size_of::<UniformBufferLayout>(), 40);
        for (i, &cap) in BUCKET_CAPS.iter().enumerate() {
            let lay = &BUCKET_LAYOUTS[i];
            let expected = (cap * PRIM_BYTES) as u32;
            assert_eq!(lay.constant_buffer_size, expected);
            assert_eq!(lay.resource_offset, 0);
            assert_eq!(lay.resources_num, 0);
            assert_eq!(lay.hash, expected);
            assert_eq!(lay.computed_hash, 1);
        }
    }

    #[test]
    fn remap_and_bss_tables_roundtrip() {
        let rt = RemapTable::new();
        let mut r = Remap::default();
        r.uniform_buffer[2] = 7;
        rt.insert(0x1234_5670, r);
        assert_eq!(rt.get(0x1234_5670).unwrap().uniform_buffer[2], 7);
        assert!(rt.get(0x9999_0000).is_none());

        let bt = BssTable::new();
        let info = BssShaders { normal_vs: 0x100, instanced_vs: 0x200, ps: 0x300, prim_d3d: 2, prim_vk: 1 };
        bt.insert(0xdead_beef_0010, info);
        let got = bt.get(0xdead_beef_0010).unwrap();
        assert_eq!((got.normal_vs, got.instanced_vs, got.prim_d3d, got.prim_vk), (0x100, 0x200, 2, 1));
    }

    #[test]
    fn primitive_cache_insert_update_invalidate() {
        let pc = PrimitiveCache::new();
        let mut a = [0u8; PRIM_BYTES];
        a[0] = 42;
        a[PRIM_BYTES - 1] = 99;
        pc.insert(0x4000_0010, a);
        assert_eq!(pc.get(0x4000_0010).unwrap()[0], 42);
        assert_eq!(pc.get(0x4000_0010).unwrap()[PRIM_BYTES - 1], 99);

        let mut b = [0u8; PRIM_BYTES];
        b[0] = 77;
        pc.insert(0x4000_0010, b);
        assert_eq!(pc.get(0x4000_0010).unwrap()[0], 77);

        pc.invalidate(0x4000_0010);
        assert!(pc.get(0x4000_0010).is_none());
    }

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

    #[test]
    fn blend_and_depth_predicates_match_pdb_offsets() {
        // Synthetic FVulkanBlendState (352 bytes): all blendEnable == 0 -> opaque.
        let mut bs = vec![0u8; 352];
        assert!(unsafe { blend_is_opaque(bs.as_mut_ptr() as *mut c_void) });
        // Enable blending on attachment 2 (+0x18 + 2*32) -> translucent.
        bs[0x18 + 64] = 1;
        assert!(!unsafe { blend_is_opaque(bs.as_mut_ptr() as *mut c_void) });

        // Synthetic FVulkanDepthStencilState (152 bytes): depthTest + depthWrite, no stencil -> order-independent.
        let mut ds = vec![0u8; 152];
        ds[0x28 + 0x14] = 1; // depthTestEnable
        ds[0x28 + 0x18] = 1; // depthWriteEnable
        assert!(unsafe { depth_stencil_is_order_independent(ds.as_mut_ptr() as *mut c_void) });
        // Stencil enabled with EQUAL (2) -> NOT order-independent.
        ds[0x28 + 0x24] = 1; // stencilTestEnable
        ds[0x28 + 0x34] = 2; // front.compareOp
        ds[0x28 + 0x50] = 2; // back.compareOp
        assert!(!unsafe { depth_stencil_is_order_independent(ds.as_mut_ptr() as *mut c_void) });
        // Stencil enabled with ALWAYS (7) on both faces -> order-independent constant mask write.
        ds[0x28 + 0x34] = 7;
        ds[0x28 + 0x50] = 7;
        assert!(unsafe { depth_stencil_is_order_independent(ds.as_mut_ptr() as *mut c_void) });
    }
}
