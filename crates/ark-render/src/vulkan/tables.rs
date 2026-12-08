//! Lock-free shader RemapTable, BoundShaderState map, Primitive UB cache, and state predicates.
use super::*;

pub(super) const REMAP_SLOTS: usize = 1 << 16;
pub(super) const REMAP_MASK: usize = REMAP_SLOTS - 1;

pub(super) struct RemapSlot {
    pub(super) shader: AtomicUsize,
    pub(super) remap: AtomicPtr<Remap>,
}

pub(super) struct RemapTable {
    pub(super) slots: Box<[RemapSlot]>,
    pub(super) write_lock: Mutex<()>,
}

impl RemapTable {
    pub(super) fn new() -> Self {
        let slots: Vec<RemapSlot> = (0..REMAP_SLOTS)
            .map(|_| RemapSlot { shader: AtomicUsize::new(0), remap: AtomicPtr::new(std::ptr::null_mut()) })
            .collect();
        RemapTable { slots: slots.into_boxed_slice(), write_lock: Mutex::new(()) }
    }

    #[inline]
    pub(super) fn hash(shader: usize) -> usize {
        ((shader >> 4).wrapping_mul(0x9e3779b97f4a7c15) >> 48) as usize
    }

    pub(super) fn insert(&self, shader: usize, remap: Remap) {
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
    pub(super) fn get(&self, shader: usize) -> Option<&Remap> {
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
pub(super) struct BssShaders {
    pub(super) normal_vs: usize,
    pub(super) instanced_vs: usize,
    pub(super) ps: usize,
    pub(super) prim_d3d: u16,
    pub(super) prim_vk: u16,
}

pub(super) const BSS_SLOTS: usize = 1 << 15;
pub(super) const BSS_MASK: usize = BSS_SLOTS - 1;

pub(super) struct BssSlot {
    pub(super) bss: AtomicUsize,
    pub(super) val: AtomicPtr<BssShaders>,
}

pub(super) struct BssTable {
    pub(super) slots: Box<[BssSlot]>,
    pub(super) write_lock: Mutex<()>,
}

impl BssTable {
    pub(super) fn new() -> Self {
        let slots: Vec<BssSlot> = (0..BSS_SLOTS)
            .map(|_| BssSlot { bss: AtomicUsize::new(0), val: AtomicPtr::new(std::ptr::null_mut()) })
            .collect();
        BssTable { slots: slots.into_boxed_slice(), write_lock: Mutex::new(()) }
    }

    #[inline]
    pub(super) fn hash(k: usize) -> usize {
        ((k >> 4).wrapping_mul(0x9e3779b97f4a7c15) >> 49) as usize
    }

    pub(super) fn insert(&self, bss: usize, info: BssShaders) {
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
    pub(super) fn get(&self, bss: usize) -> Option<BssShaders> {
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
pub(super) const PRIM_CACHE_SLOTS: usize = 1 << 16;
pub(super) const PRIM_CACHE_MASK: usize = PRIM_CACHE_SLOTS - 1;

pub(super) struct PrimSlot {
    pub(super) ub: AtomicUsize,
    pub(super) bytes: AtomicPtr<[u8; PRIM_BYTES]>,
}

pub(super) struct PrimitiveCache {
    pub(super) slots: Box<[PrimSlot]>,
    pub(super) write_lock: Mutex<()>,
}

impl PrimitiveCache {
    pub(super) fn new() -> Self {
        let slots: Vec<PrimSlot> = (0..PRIM_CACHE_SLOTS)
            .map(|_| PrimSlot { ub: AtomicUsize::new(0), bytes: AtomicPtr::new(std::ptr::null_mut()) })
            .collect();
        PrimitiveCache { slots: slots.into_boxed_slice(), write_lock: Mutex::new(()) }
    }

    #[inline]
    pub(super) fn hash(ub: usize) -> usize {
        ((ub >> 4).wrapping_mul(0x9e3779b97f4a7c15) >> 48) as usize
    }

    pub(super) fn insert(&self, ub: usize, data: [u8; PRIM_BYTES]) {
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
    pub(super) fn get(&self, ub: usize) -> Option<&[u8; PRIM_BYTES]> {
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
    pub(super) fn invalidate(&self, ub: usize) {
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

pub(super) static REMAPS: OnceLock<RemapTable> = OnceLock::new();
pub(super) static BSS_MAP: OnceLock<BssTable> = OnceLock::new();
pub(super) static PRIM_CACHE: OnceLock<PrimitiveCache> = OnceLock::new();
pub(super) static VS_RAW_BYTES: OnceLock<Mutex<HashMap<usize, (Box<[u8]>, u64)>>> = OnceLock::new();
pub(super) static INSTANCED_VS_CACHE: OnceLock<Mutex<HashMap<usize, Option<(usize, u16, u16)>>>> = OnceLock::new();
pub(super) static PLATFORM: OnceLock<(usize, usize)> = OnceLock::new();
pub(super) static INSTANCING_ENABLED: OnceLock<bool> = OnceLock::new();
pub(super) static PASS_BATCH_ENABLED: OnceLock<bool> = OnceLock::new();

pub(super) type MultiBufLock = unsafe extern "system" fn(*mut c_void, u8, i32, u32, u32) -> *mut c_void;
pub(super) type MultiBufUnlock = unsafe extern "system" fn(*mut c_void, u8);
pub(super) static MULTI_LOCK: OnceLock<Option<(MultiBufLock, MultiBufUnlock)>> = OnceLock::new();

pub(super) static INSTANCED_BATCHES: AtomicU64 = AtomicU64::new(0);
pub(super) static INSTANCED_DRAWS_SAVED: AtomicU64 = AtomicU64::new(0);

pub fn instancing_stats() -> (u64, u64) {
    (INSTANCED_BATCHES.load(Relaxed), INSTANCED_DRAWS_SAVED.load(Relaxed))
}

pub(super) fn remaps() -> &'static RemapTable {
    REMAPS.get_or_init(RemapTable::new)
}
pub(super) fn bss_map() -> &'static BssTable {
    BSS_MAP.get_or_init(BssTable::new)
}
pub(super) fn prim_cache() -> &'static PrimitiveCache {
    PRIM_CACHE.get_or_init(PrimitiveCache::new)
}
pub(super) fn vs_raw_bytes() -> &'static Mutex<HashMap<usize, (Box<[u8]>, u64)>> {
    VS_RAW_BYTES.get_or_init(|| Mutex::new(HashMap::with_capacity(1024)))
}
pub(super) fn instanced_vs_cache() -> &'static Mutex<HashMap<usize, Option<(usize, u16, u16)>>> {
    INSTANCED_VS_CACHE.get_or_init(|| Mutex::new(HashMap::with_capacity(512)))
}
pub(super) fn instancing_enabled() -> bool {
    *INSTANCING_ENABLED.get_or_init(|| !crate::has_switch("-noarkinstancing"))
}
pub(super) fn pass_batch_enabled() -> bool {
    *PASS_BATCH_ENABLED.get_or_init(|| instancing_enabled() && !crate::has_switch("-noarkpassbatch"))
}

/// Returns true if every color attachment in `FVulkanBlendState` has `blendEnable == 0`.
/// Layout verified from ShooterGame.pdb: `BlendStates[8]` (`VkPipelineColorBlendAttachmentState`,
/// 32 bytes each, `blendEnable: u32` at `+0x00`) sits at `+0x18`.
pub(super) unsafe fn blend_is_opaque(bs: *mut c_void) -> bool {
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
pub(super) unsafe fn depth_stencil_is_order_independent(ds: *mut c_void) -> bool {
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
pub(super) unsafe fn vdecl_is_instanced(vdecl: *mut c_void) -> bool {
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
pub(super) fn get_or_create_instanced_vs(rhi: *mut c_void, normal_vs: usize) -> Option<(usize, u16, u16)> {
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

#[cfg(test)]
mod tests {
    use super::*;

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

}
