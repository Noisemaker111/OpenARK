//! FVulkanDynamicRHI vtable installer, DXBC->SPIR-V shader creation, and binding-index remapper.
mod batcher;
mod tables;

pub use batcher::{flush_current_thread, has_pending_batch};
pub use tables::instancing_stats;
use batcher::*;
use tables::*;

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

