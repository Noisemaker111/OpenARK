//! Process-wide Windows x64 hook registry owned by `d3d11.dll` (`ark-loader`).
//!
//! Every detour and vtable hook jumps through a loader-owned 8-byte aligned indirect jump
//! stub (`nop; nop; jmp qword ptr [rip + 0]; dq target_slot`), so hot-swapping
//! `ark_payload.dll` between frames redirects or detaches every hook with a single atomic
//! 8-byte store without rewriting live `.text` or vtables while worker threads run.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

struct ExecPool {
    base: *mut u8,
    used: usize,
    cap: usize,
}
unsafe impl Send for ExecPool {}

static ANY_POOL: Mutex<ExecPool> = Mutex::new(ExecPool { base: std::ptr::null_mut(), used: 0, cap: 0 });
static NEAR_POOL: Mutex<ExecPool> = Mutex::new(ExecPool { base: std::ptr::null_mut(), used: 0, cap: 0 });

fn alloc_exec(size: usize) -> Result<*mut u8, &'static str> {
    let aligned = (size + 15) & !15;
    let mut g = ANY_POOL.lock().unwrap();
    if g.base.is_null() || g.used + aligned > g.cap {
        let alloc_sz = aligned.max(65536);
        let p = unsafe { VirtualAlloc(std::ptr::null(), alloc_sz, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
        if p.is_null() {
            return Err("VirtualAlloc failed");
        }
        g.base = p as *mut u8;
        g.used = 0;
        g.cap = alloc_sz;
    }
    let ptr = unsafe { g.base.add(g.used) };
    g.used += aligned;
    Ok(ptr)
}

/// Allocates RWX memory within +/-1.25 GB of `anchor` so RIP-relative `disp32` instructions
/// copied into a trampoline can be cleanly relocated.
fn alloc_exec_near(anchor: usize, size: usize) -> Result<*mut u8, &'static str> {
    let aligned = (size + 15) & !15;
    let mut g = NEAR_POOL.lock().unwrap();
    let in_range = |p: usize| (p as isize).wrapping_sub(anchor as isize).unsigned_abs() < 0x5000_0000;
    if g.base.is_null() || g.used + aligned > g.cap || !in_range(g.base as usize) {
        let mut found = std::ptr::null_mut();
        let base_aligned = anchor & !0xffffusize;
        for step in 1usize..1280 {
            let delta = step * 0x10_0000;
            for cand in [base_aligned.wrapping_add(delta), base_aligned.wrapping_sub(delta)] {
                if cand < 0x1000_0000 || !in_range(cand) {
                    continue;
                }
                let p = unsafe { VirtualAlloc(cand as *const c_void, 65536, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) };
                if !p.is_null() && in_range(p as usize) {
                    found = p as *mut u8;
                    break;
                }
            }
            if !found.is_null() {
                break;
            }
        }
        if found.is_null() {
            return Err("near VirtualAlloc failed");
        }
        g.base = found;
        g.used = 0;
        g.cap = 65536;
    }
    let ptr = unsafe { g.base.add(g.used) };
    g.used += aligned;
    Ok(ptr)
}

#[inline]
pub(crate) unsafe fn write_abs_jmp14(dst: *mut u8, target: usize) {
    // ff 25 00 00 00 00 <u64> (14 bytes, touches zero registers)
    unsafe {
        *dst = 0xff;
        *dst.add(1) = 0x25;
        std::ptr::write_unaligned(dst.add(2) as *mut u32, 0);
        std::ptr::write_unaligned(dst.add(6) as *mut u64, target as u64);
    }
}

/// Allocates an 8-byte aligned indirect jump stub:
///   +0: 90 90                (nop; nop)
///   +2: ff 25 00 00 00 00    (jmp qword ptr [rip + 0])
///   +8: <8-byte aligned AtomicUsize target>
fn alloc_aligned_stub(initial_target: usize) -> Result<(usize, usize), &'static str> {
    let raw = alloc_exec(24)? as usize;
    let stub = (raw + 7) & !7;
    let target_slot = stub + 8;
    unsafe {
        std::ptr::copy_nonoverlapping([0x90u8, 0x90, 0xff, 0x25, 0, 0, 0, 0].as_ptr(), stub as *mut u8, 8);
        (*(target_slot as *const AtomicUsize)).store(initial_target, Ordering::Release);
        FlushInstructionCache(GetCurrentProcess(), stub as *const c_void, 16);
    }
    Ok((stub, target_slot))
}

#[inline]
unsafe fn set_target(target_slot: usize, target: usize) {
    unsafe { (*(target_slot as *const AtomicUsize)).store(target, Ordering::Release) };
}

pub(crate) unsafe fn patch_code(dst: *mut u8, bytes: &[u8]) -> Result<(), &'static str> {
    let mut old = 0u32;
    if unsafe { VirtualProtect(dst.cast(), bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
        return Err("VirtualProtect failed");
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let mut _ign = 0u32;
        VirtualProtect(dst.cast(), bytes.len(), old, &mut _ign);
        FlushInstructionCache(GetCurrentProcess(), dst.cast(), bytes.len());
    }
    Ok(())
}

pub(crate) unsafe fn patch_vtable_raw(vt_addr: usize, slot: usize, target: usize) -> Result<(), &'static str> {
    let entry_ptr = (vt_addr + slot * 8) as *mut usize;
    let mut old = 0u32;
    if unsafe { VirtualProtect(entry_ptr as *const c_void, 8, PAGE_READWRITE, &mut old) } == 0 {
        return Err("VirtualProtect on vtable failed");
    }
    unsafe {
        (*(entry_ptr as *const AtomicUsize)).store(target, Ordering::Release);
        let mut _ign = 0u32;
        VirtualProtect(entry_ptr as *const c_void, 8, old, &mut _ign);
    }
    Ok(())
}

unsafe fn patch_jmp14_code(target: usize, patch_len: usize, stub: usize) -> Result<(), &'static str> {
    let mut buf = vec![0x90u8; patch_len];
    unsafe { write_abs_jmp14(buf.as_mut_ptr(), stub) };
    unsafe { patch_code(target as *mut u8, &buf) }
}

struct DetourEntry {
    expected: Vec<u8>,
    original: usize,
    target_slot: usize,
}

struct ReplaceEntry {
    orig_bytes: Vec<u8>,
    stub: usize,
    target_slot: usize,
    active: bool,
}

struct VtableEntry {
    orig_fn: usize,
    target_slot: usize,
}

struct StaticPatchEntry {
    expected: Vec<u8>,
    current: Vec<u8>,
}

#[derive(Default)]
struct Registry {
    detours: HashMap<usize, DetourEntry>,
    replaces: HashMap<usize, ReplaceEntry>,
    /// Keyed strictly by `(vt_addr, slot)` so `hook_vtable` and `hook_vtable_slot` never collide.
    vtables: HashMap<(usize, usize), VtableEntry>,
    static_patches: HashMap<usize, StaticPatchEntry>,
}

static REGISTRY: Mutex<Option<Registry>> = Mutex::new(None);

fn with_registry<R>(f: impl FnOnce(&mut Registry) -> R) -> R {
    let mut g = REGISTRY.lock().unwrap();
    f(g.get_or_insert_with(Registry::default))
}

unsafe fn install_detour_impl(
    addr: usize,
    expected: &[u8],
    rip: Option<(usize, usize)>,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> Result<usize, &'static str> {
    let n = expected.len();
    if n < 14 {
        return Err("prologue shorter than 14 bytes");
    }
    if let Some((disp_off, insn_end)) = rip {
        if disp_off + 4 > insn_end || insn_end > n {
            return Err("invalid RIP-relative prologue bounds");
        }
    }
    with_registry(|reg| {
        if let Some(entry) = reg.detours.get(&addr) {
            if entry.expected != expected {
                return Err("prologue mismatch re-hooking detour");
            }
            unsafe {
                if !orig_slot.is_null() {
                    (*orig_slot).store(entry.original, Ordering::Release);
                }
                set_target(entry.target_slot, replacement);
            }
            return Ok(entry.original);
        }
        let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, n) };
        if cur != expected {
            return Err("prologue bytes do not match this build");
        }
        let (tramp, patched_disp) = if let Some((disp_off, insn_end)) = rip {
            let old_disp = i32::from_le_bytes(cur[disp_off..disp_off + 4].try_into().unwrap());
            let abs_target = (addr + insn_end).wrapping_add_signed(old_disp as isize);
            let tramp = alloc_exec_near(abs_target, n + 14)?;
            let new_disp = i32::try_from((abs_target as isize) - ((tramp as usize + insn_end) as isize))
                .map_err(|_| "relocated RIP disp32 out of range")?;
            (tramp, Some((disp_off, new_disp)))
        } else {
            (alloc_exec(n + 14)?, None)
        };
        let (stub, target_slot) = alloc_aligned_stub(replacement)?;
        unsafe {
            std::ptr::copy_nonoverlapping(expected.as_ptr(), tramp, n);
            if let Some((disp_off, new_disp)) = patched_disp {
                std::ptr::copy_nonoverlapping(new_disp.to_le_bytes().as_ptr(), tramp.add(disp_off), 4);
            }
            write_abs_jmp14(tramp.add(n), addr + n);
            FlushInstructionCache(GetCurrentProcess(), tramp.cast(), n + 14);
            if !orig_slot.is_null() {
                (*orig_slot).store(tramp as usize, Ordering::Release);
            }
            patch_jmp14_code(addr, n, stub)?;
        }
        reg.detours.insert(addr, DetourEntry { expected: expected.to_vec(), original: tramp as usize, target_slot });
        Ok(tramp as usize)
    })
}

/// Detours `addr` (first bytes `expected`, >= 14 RIP-independent bytes) through a loader stub.
pub unsafe fn hook_detour(
    addr: usize,
    expected: &[u8],
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> Result<usize, &'static str> {
    unsafe { install_detour_impl(addr, expected, None, replacement, orig_slot) }
}

/// Like `hook_detour`, relocating one RIP-relative `disp32` operand in a near trampoline.
pub unsafe fn hook_detour_rip(
    addr: usize,
    expected: &[u8],
    rip_disp_off: usize,
    rip_insn_end: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> Result<usize, &'static str> {
    unsafe { install_detour_impl(addr, expected, Some((rip_disp_off, rip_insn_end)), replacement, orig_slot) }
}

/// Replaces `addr` (first bytes `expected`, >= 14 bytes) via a loader stub without calling original.
/// Detaching restores the saved original bytes; re-attaching re-patches `addr` to the stub.
pub unsafe fn hook_replace(addr: usize, expected: &[u8], replacement: usize) -> Result<(), &'static str> {
    if expected.len() < 14 {
        return Err("replace expected bytes shorter than 14");
    }
    with_registry(|reg| {
        if let Some(entry) = reg.replaces.get_mut(&addr) {
            if entry.orig_bytes != expected {
                return Err("expected bytes mismatch re-hooking replace");
            }
            unsafe { set_target(entry.target_slot, replacement) };
            if !entry.active {
                unsafe { patch_jmp14_code(addr, entry.orig_bytes.len(), entry.stub)? };
                entry.active = true;
            }
            return Ok(());
        }
        let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, expected.len()) };
        if cur != expected {
            return Err("replace bytes do not match this build");
        }
        let (stub, target_slot) = alloc_aligned_stub(replacement)?;
        unsafe { patch_jmp14_code(addr, expected.len(), stub)? };
        reg.replaces.insert(addr, ReplaceEntry { orig_bytes: expected.to_vec(), stub, target_slot, active: true });
        Ok(())
    })
}

unsafe fn install_vtable_slot_locked(
    reg: &mut Registry,
    vt_addr: usize,
    slot: usize,
    orig_fn: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> Result<(), &'static str> {
    if let Some(entry) = reg.vtables.get(&(vt_addr, slot)) {
        unsafe {
            if !orig_slot.is_null() {
                (*orig_slot).store(entry.orig_fn, Ordering::Release);
            }
            set_target(entry.target_slot, replacement);
        }
        return Ok(());
    }
    let (stub, target_slot) = alloc_aligned_stub(replacement)?;
    unsafe {
        if !orig_slot.is_null() {
            (*orig_slot).store(orig_fn, Ordering::Release);
        }
        patch_vtable_raw(vt_addr, slot, stub)?;
    }
    reg.vtables.insert((vt_addr, slot), VtableEntry { orig_fn, target_slot });
    Ok(())
}

/// Hooks the vtable slot matching `orig_fn` inside `vt_addr[0..max_slots]` through a loader stub.
pub unsafe fn hook_vtable(
    vt_addr: usize,
    max_slots: usize,
    orig_fn: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> Result<(), &'static str> {
    with_registry(|reg| {
        if let Some((&(_, slot), _)) = reg.vtables.iter().find(|&(&(v, _), e)| v == vt_addr && e.orig_fn == orig_fn) {
            return unsafe { install_vtable_slot_locked(reg, vt_addr, slot, orig_fn, replacement, orig_slot) };
        }
        let Some(slot) = (0..max_slots).find(|&i| unsafe { *((vt_addr + i * 8) as *const usize) } == orig_fn) else {
            return Err("orig_fn not found in vtable");
        };
        unsafe { install_vtable_slot_locked(reg, vt_addr, slot, orig_fn, replacement, orig_slot) }
    })
}

/// Hooks an explicit vtable index `vt_addr[slot]` through a loader stub.
pub unsafe fn hook_vtable_slot(
    vt_addr: usize,
    slot: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> Result<(), &'static str> {
    with_registry(|reg| {
        let orig_fn = reg
            .vtables
            .get(&(vt_addr, slot))
            .map(|e| e.orig_fn)
            .unwrap_or_else(|| unsafe { *((vt_addr + slot * 8) as *const usize) });
        unsafe { install_vtable_slot_locked(reg, vt_addr, slot, orig_fn, replacement, orig_slot) }
    })
}

/// Idempotent static byte patch (safe across payload hot-swaps).
pub unsafe fn patch_bytes_once(addr: usize, expected: &[u8], replacement: &[u8]) -> Result<(), &'static str> {
    if expected.len() != replacement.len() || expected.is_empty() {
        return Err("patch_bytes_once length mismatch");
    }
    with_registry(|reg| {
        if let Some(entry) = reg.static_patches.get_mut(&addr) {
            if entry.current == replacement && (entry.expected == expected || entry.current == expected) {
                return Ok(());
            }
            if entry.expected != expected {
                return Err("static patch expected mismatch");
            }
            unsafe { patch_code(addr as *mut u8, replacement)? };
            entry.current = replacement.to_vec();
            return Ok(());
        }
        let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, expected.len()) };
        if cur == replacement {
            reg.static_patches.insert(addr, StaticPatchEntry { expected: expected.to_vec(), current: replacement.to_vec() });
            return Ok(());
        }
        if cur != expected {
            return Err("static patch bytes do not match");
        }
        unsafe { patch_code(addr as *mut u8, replacement)? };
        reg.static_patches.insert(addr, StaticPatchEntry { expected: expected.to_vec(), current: replacement.to_vec() });
        Ok(())
    })
}

/// Atomically points every detour and vtable stub back to the game's original code, and
/// restores `hook_replace` original bytes. Called strictly between frames before
/// activating a new payload generation or rolling back.
pub fn detach_all() -> usize {
    with_registry(|reg| {
        let mut n = 0;
        for entry in reg.detours.values() {
            unsafe { set_target(entry.target_slot, entry.original) };
            n += 1;
        }
        for entry in reg.vtables.values() {
            unsafe { set_target(entry.target_slot, entry.orig_fn) };
            n += 1;
        }
        for (&addr, entry) in reg.replaces.iter_mut() {
            if entry.active {
                if unsafe { patch_code(addr as *mut u8, &entry.orig_bytes) }.is_ok() {
                    entry.active = false;
                    n += 1;
                }
            }
        }
        n
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    static ORIG_DETOUR: AtomicUsize = AtomicUsize::new(0);
    static ORIG_RIP: AtomicUsize = AtomicUsize::new(0);
    static ORIG_VT: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn detour_v1(x: i32) -> i32 {
        let orig: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_DETOUR.load(Ordering::Acquire)) };
        orig(x) + 10
    }

    extern "system" fn detour_v2(x: i32) -> i32 {
        let orig: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_DETOUR.load(Ordering::Acquire)) };
        orig(x) + 100
    }

    extern "system" fn rip_v1(x: i32) -> i32 {
        let orig: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_RIP.load(Ordering::Acquire)) };
        orig(x) + 5
    }

    extern "system" fn vt_orig(x: i32) -> i32 {
        x * 2
    }

    extern "system" fn vt_v1(x: i32) -> i32 {
        let orig: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_VT.load(Ordering::Acquire)) };
        orig(x) + 1
    }

    extern "system" fn vt_v2(x: i32) -> i32 {
        let orig: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_VT.load(Ordering::Acquire)) };
        orig(x) + 20
    }

    #[test]
    fn detour_hotswap_detach_and_reattach() {
        let mut code = [0x90u8; 20];
        code[14..18].copy_from_slice(&[0x8d, 0x41, 0x01, 0xc3]); // lea eax, [rcx + 1]; ret
        let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
        assert!(!page.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            FlushInstructionCache(GetCurrentProcess(), page.cast(), code.len());
        }
        let fn_addr = page as usize;
        let call: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(fn_addr) };
        assert_eq!(call(5), 6);

        let orig1 = unsafe { hook_detour(fn_addr, &code[..14], detour_v1 as *const () as usize, &ORIG_DETOUR) }.unwrap();
        assert_eq!(call(5), 16);

        let orig2 = unsafe { hook_detour(fn_addr, &code[..14], detour_v2 as *const () as usize, &ORIG_DETOUR) }.unwrap();
        assert_eq!(orig1, orig2);
        assert_eq!(call(5), 106);

        assert!(detach_all() >= 1);
        assert_eq!(call(5), 6);

        let orig3 = unsafe { hook_detour(fn_addr, &code[..14], detour_v1 as *const () as usize, &ORIG_DETOUR) }.unwrap();
        assert_eq!(orig1, orig3);
        assert_eq!(call(5), 16);
    }

    #[test]
    fn detour_rip_relocates_disp32_and_detaches() {
        // Page layout: [0..24] code: `mov eax, [rip + disp32]` (6B, disp at 2..6, end 6) + 8 nops + `add eax, ecx; ret`
        //              [64..68] u32 constant = 40
        let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
        assert!(!page.is_null());
        let mut code = [0x90u8; 20];
        let disp: i32 = 64 - 6;
        code[0] = 0x8b;
        code[1] = 0x05;
        code[2..6].copy_from_slice(&disp.to_le_bytes());
        code[14..17].copy_from_slice(&[0x01, 0xc8, 0xc3]); // add eax, ecx; ret
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            *(page.add(64) as *mut i32) = 40;
            FlushInstructionCache(GetCurrentProcess(), page.cast(), 128);
        }
        let fn_addr = page as usize;
        let call: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(fn_addr) };
        assert_eq!(call(2), 42);

        unsafe { hook_detour_rip(fn_addr, &code[..14], 2, 6, rip_v1 as *const () as usize, &ORIG_RIP) }.unwrap();
        assert_eq!(call(2), 47);

        detach_all();
        assert_eq!(call(2), 42);
    }

    #[test]
    fn vtable_hotswap_slot_unification_and_detach() {
        let mut vt: [usize; 4] = [0, vt_orig as *const () as usize, 0, 0];
        let vt_addr = vt.as_mut_ptr() as usize;
        let call_slot = |t: &[usize; 4], x: i32| -> i32 {
            let f: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(t[1]) };
            f(x)
        };
        assert_eq!(call_slot(&vt, 7), 14);

        unsafe { hook_vtable(vt_addr, 4, vt_orig as *const () as usize, vt_v1 as *const () as usize, &ORIG_VT) }.unwrap();
        assert_eq!(call_slot(&vt, 7), 15);

        // Re-hooking the same slot by index reuses the unified entry instead of wrapping the stub.
        unsafe { hook_vtable_slot(vt_addr, 1, vt_v2 as *const () as usize, &ORIG_VT) }.unwrap();
        assert_eq!(call_slot(&vt, 7), 34);

        detach_all();
        assert_eq!(call_slot(&vt, 7), 14);
    }

    #[test]
    fn patch_bytes_once_is_idempotent_across_swaps() {
        let mut mem = [0x11u8, 0x22, 0x33, 0x44];
        let addr = mem.as_mut_ptr() as usize;
        unsafe { patch_bytes_once(addr, &[0x11, 0x22, 0x33, 0x44], &[0xaa, 0xbb, 0xcc, 0xdd]) }.unwrap();
        assert_eq!(mem, [0xaa, 0xbb, 0xcc, 0xdd]);
        unsafe { patch_bytes_once(addr, &[0x11, 0x22, 0x33, 0x44], &[0xaa, 0xbb, 0xcc, 0xdd]) }.unwrap();
        assert_eq!(mem, [0xaa, 0xbb, 0xcc, 0xdd]);
        unsafe { patch_bytes_once(addr, &[0xaa, 0xbb, 0xcc, 0xdd], &[0xaa, 0xbb, 0xcc, 0xdd]) }.unwrap();
        assert_eq!(mem, [0xaa, 0xbb, 0xcc, 0xdd]);
    }
}
