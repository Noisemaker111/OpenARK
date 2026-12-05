//! Runs the game on the Vulkan renderer Unreal already linked into ShooterGame.exe
//! (`FVulkanDynamicRHI`, chosen by the `-vulkan` launch option) with the game's own
//! cooked D3D11 shaders.
//!
//! Three things stand between that renderer and the game, all fixed here:
//! - It asks for Vulkan shader maps, which ARK never cooked. After its `Init` the shader
//!   platform is set back to `SP_PCD3D_SM5`, so the engine loads the D3D11 shaders.
//! - It cannot read D3D11 shader code. Each `RHICreate*Shader` call gets the code
//!   converted (`dxbc::unreal::convert`: DXBC -> SPIR-V plus the header it expects).
//! - The game's shader parameters name D3D registers (t#, s#, u#, b#), while the Vulkan
//!   renderer indexes its own per-shader lists. Each bind call has its index rewritten
//!   with the map the conversion produced for that shader.
//!
//! The class vtables are patched in place, so every context the renderer creates
//! (immediate and parallel) goes through the same methods.
use crate::rhi;
use crate::rhi_table::Swapped;
use core::ffi::c_void;
use dxbc::unreal::{NONE, Remap};
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Mutex, OnceLock};

const DYN: usize = 0;
const CTX: usize = 1;

// Wait-free open-addressing map from shader pointer -> Remap so parallel RHI bind calls
// (tens of thousands per frame) never contend on a shared RwLock.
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
                // Overwrite in place (e.g. reused shader address); leak previous 336 B so
                // concurrent readers never see freed memory.
                slot.remap.store(boxed, Release);
                return;
            }
        }
        // Table unexpectedly full; drop unused allocation.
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

static REMAPS: OnceLock<RemapTable> = OnceLock::new();
static PLATFORM: OnceLock<(usize, usize)> = OnceLock::new();

fn remaps() -> &'static RemapTable {
    REMAPS.get_or_init(RemapTable::new)
}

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
    let mut n = 0;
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
            Kind::UniformBuffer
        } else if slot.name.starts_with("RHISetUAVParameter") {
            Kind::Uav
        } else {
            continue;
        };
        // The UAV setter with an initial count takes one more argument; the rest are
        // (this, shader, index, resource).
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
    crate::log(&format!("vulkan: renderer methods patched ({n} slots changed, all {} timed)", rhi::dynamic_rhi::SLOTS + rhi::command_context::SLOTS));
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
    // Shaders this layer did not convert keep their indices.
    let Some(r) = remaps().get(shader as usize) else { return Some(i) };
    let v = match kind {
        Kind::Srv => r.srv.get(i as usize),
        Kind::Sampler => r.sampler.get(i as usize),
        Kind::Uav => r.uav.get(i as usize),
        Kind::UniformBuffer => r.uniform_buffer.get(i as usize),
        Kind::None => return Some(i),
    };
    // NONE: the shader never reads that register, so there is nothing to bind.
    v.copied().filter(|&x| x != NONE).map(u32::from)
}

unsafe extern "system" fn bind<const SLOT: usize>(this: *mut c_void, shader: *mut c_void, i: u32, res: *mut c_void) {
    let kind = match BIND_KIND[SLOT].load(Relaxed) {
        1 => Kind::Srv,
        2 => Kind::Sampler,
        3 => Kind::Uav,
        4 => Kind::UniformBuffer,
        _ => Kind::None,
    };
    let Some(i) = index(shader, kind, i) else { return };
    let f: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void) = unsafe { core::mem::transmute(crate::hooks::original(CTX, SLOT)) };
    unsafe { f(this, shader, i, res) }
}

unsafe extern "system" fn bind_uav_count(this: *mut c_void, shader: *mut c_void, i: u32, uav: *mut c_void, count: u32) {
    let Some(i) = index(shader, Kind::Uav, i) else { return };
    let f: rhi::command_context::sig::RHISetUAVParameter =
        unsafe { core::mem::transmute(crate::hooks::original(CTX, rhi::command_context::slot::RHISetUAVParameter)) };
    unsafe { f(this, shader, i, uav, count) }
}

type Bind = unsafe extern "system" fn(*mut c_void, *mut c_void, u32, *mut c_void);

/// `bind::<N>` for the first 128 context slots (the bind methods sit at 7..72), so a
/// slot's own number picks its original.
const BINDERS: [Bind; 128] = seq_macro::seq!(N in 0..128 { [#(bind::<N>,)*] });
