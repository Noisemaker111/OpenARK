// hook_registry.rs — Atomic indirect-jump stub hook registry owned by asa-client-loader (`VERSION.dll`)
// so hot-swapping `asa_client_payload.dll` atomically flips 8-byte jump targets with zero code-patching races.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::win32::{
    FlushInstructionCache, GetCurrentProcess, MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE,
    VirtualAlloc, VirtualProtect,
};

struct ExecPool {
    base: *mut u8,
    used: usize,
    cap: usize,
}
unsafe impl Send for ExecPool {}

static ANY_POOL: Mutex<ExecPool> = Mutex::new(ExecPool {
    base: std::ptr::null_mut(),
    used: 0,
    cap: 0,
});
static NEAR_POOL: Mutex<ExecPool> = Mutex::new(ExecPool {
    base: std::ptr::null_mut(),
    used: 0,
    cap: 0,
});

fn alloc_exec(size: usize) -> Result<*mut u8, &'static str> {
    let aligned = (size + 15) & !15;
    let mut g = ANY_POOL.lock().unwrap();
    if g.base.is_null() || g.used + aligned > g.cap {
        let alloc_sz = aligned.max(65536);
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                alloc_sz,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        };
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

fn alloc_exec_near(anchor: usize, size: usize) -> Result<*mut u8, &'static str> {
    let aligned = (size + 15) & !15;
    let mut g = NEAR_POOL.lock().unwrap();
    let in_range = |p: usize| (p as isize).wrapping_sub(anchor as isize).unsigned_abs() < 0x5000_0000;
    if g.base.is_null() || g.used + aligned > g.cap || !in_range(g.base as usize) {
        let mut found = std::ptr::null_mut();
        let base_aligned = anchor & !0xffffusize;
        for step in 1usize..1280 {
            let delta = step * 0x10_0000;
            for cand in [
                base_aligned.wrapping_add(delta),
                base_aligned.wrapping_sub(delta),
            ] {
                if cand < 0x1000_0000 || !in_range(cand) {
                    continue;
                }
                let p = unsafe {
                    VirtualAlloc(
                        cand as *const c_void,
                        65536,
                        MEM_COMMIT | MEM_RESERVE,
                        PAGE_EXECUTE_READWRITE,
                    )
                };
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
    unsafe {
        *dst = 0xff;
        *dst.add(1) = 0x25;
        std::ptr::write_unaligned(dst.add(2) as *mut u32, 0);
        std::ptr::write_unaligned(dst.add(6) as *mut u64, target as u64);
    }
}

/// 8-byte aligned indirect jump stub:
///   +0: 90 90                (nop; nop)
///   +2: ff 25 00 00 00 00    (jmp qword ptr [rip + 0])
///   +8: <AtomicUsize target>
fn alloc_aligned_stub(initial_target: usize) -> Result<(usize, usize), &'static str> {
    let raw = alloc_exec(24)? as usize;
    let stub = (raw + 7) & !7;
    let target_slot = stub + 8;
    unsafe {
        std::ptr::copy_nonoverlapping(
            [0x90u8, 0x90, 0xff, 0x25, 0, 0, 0, 0].as_ptr(),
            stub as *mut u8,
            8,
        );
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

struct StaticPatchEntry {
    expected: Vec<u8>,
    current: Vec<u8>,
}

#[derive(Default)]
struct Registry {
    detours: HashMap<usize, DetourEntry>,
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
            return Err("prologue bytes do not match");
        }
        let (tramp, patched_disp) = if let Some((disp_off, insn_end)) = rip {
            let old_disp = i32::from_le_bytes(cur[disp_off..disp_off + 4].try_into().unwrap());
            let abs_target = (addr + insn_end).wrapping_add_signed(old_disp as isize);
            let tramp = alloc_exec_near(abs_target, n + 14)?;
            let new_disp =
                i32::try_from((abs_target as isize) - ((tramp as usize + insn_end) as isize))
                    .map_err(|_| "relocated RIP disp32 out of range")?;
            (tramp, Some((disp_off, new_disp)))
        } else {
            (alloc_exec(n + 14)?, None)
        };
        let (stub, target_slot) = alloc_aligned_stub(replacement)?;
        unsafe {
            std::ptr::copy_nonoverlapping(expected.as_ptr(), tramp, n);
            if let Some((disp_off, new_disp)) = patched_disp {
                std::ptr::copy_nonoverlapping(
                    new_disp.to_le_bytes().as_ptr(),
                    tramp.add(disp_off),
                    4,
                );
            }
            write_abs_jmp14(tramp.add(n), addr + n);
            FlushInstructionCache(GetCurrentProcess(), tramp.cast(), n + 14);
            if !orig_slot.is_null() {
                (*orig_slot).store(tramp as usize, Ordering::Release);
            }
            patch_jmp14_code(addr, n, stub)?;
        }
        reg.detours.insert(
            addr,
            DetourEntry {
                expected: expected.to_vec(),
                original: tramp as usize,
                target_slot,
            },
        );
        Ok(tramp as usize)
    })
}

pub unsafe fn hook_detour(
    addr: usize,
    expected: &[u8],
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> Result<usize, &'static str> {
    unsafe { install_detour_impl(addr, expected, None, replacement, orig_slot) }
}

pub unsafe fn hook_detour_rip(
    addr: usize,
    expected: &[u8],
    rip_disp_off: usize,
    rip_insn_end: usize,
    replacement: usize,
    orig_slot: *const AtomicUsize,
) -> Result<usize, &'static str> {
    unsafe {
        install_detour_impl(
            addr,
            expected,
            Some((rip_disp_off, rip_insn_end)),
            replacement,
            orig_slot,
        )
    }
}

pub unsafe fn patch_bytes_once(
    addr: usize,
    expected: &[u8],
    replacement: &[u8],
) -> Result<(), &'static str> {
    if expected.len() != replacement.len() || expected.is_empty() {
        return Err("patch_bytes_once length mismatch");
    }
    with_registry(|reg| {
        if let Some(entry) = reg.static_patches.get_mut(&addr) {
            if entry.current == replacement
                && (entry.expected == expected || entry.current == expected)
            {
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
            reg.static_patches.insert(
                addr,
                StaticPatchEntry {
                    expected: expected.to_vec(),
                    current: replacement.to_vec(),
                },
            );
            return Ok(());
        }
        if cur != expected {
            return Err("static patch bytes do not match");
        }
        unsafe { patch_code(addr as *mut u8, replacement)? };
        reg.static_patches.insert(
            addr,
            StaticPatchEntry {
                expected: expected.to_vec(),
                current: replacement.to_vec(),
            },
        );
        Ok(())
    })
}

pub fn detach_all() -> usize {
    with_registry(|reg| {
        let mut n = 0;
        for entry in reg.detours.values() {
            unsafe { set_target(entry.target_slot, entry.original) };
            n += 1;
        }
        n
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    static ORIG_FN: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn v1_detour(x: i32) -> i32 {
        let orig: extern "system" fn(i32) -> i32 =
            unsafe { std::mem::transmute(ORIG_FN.load(Ordering::Acquire)) };
        orig(x) + 10
    }

    extern "system" fn v2_detour(x: i32) -> i32 {
        let orig: extern "system" fn(i32) -> i32 =
            unsafe { std::mem::transmute(ORIG_FN.load(Ordering::Acquire)) };
        orig(x) + 100
    }

    #[test]
    fn atomic_detour_hotswaps_and_detaches_cleanly() {
        let mut code = [0x90u8; 20];
        code[14..18].copy_from_slice(&[0x8d, 0x41, 0x01, 0xc3]); // lea eax, [rcx+1]; ret
        let page = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4096,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            )
        } as *mut u8;
        assert!(!page.is_null());
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
            FlushInstructionCache(GetCurrentProcess(), page.cast(), code.len());
        }
        let fn_addr = page as usize;
        let call: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(fn_addr) };
        assert_eq!(call(7), 8);

        let orig1 = unsafe { hook_detour(fn_addr, &code[..14], v1_detour as *const () as usize, &ORIG_FN) }.unwrap();
        assert_eq!(call(7), 18);

        assert!(detach_all() >= 1);
        assert_eq!(call(7), 8);

        let orig2 = unsafe { hook_detour(fn_addr, &code[..14], v2_detour as *const () as usize, &ORIG_FN) }.unwrap();
        assert_eq!(orig1, orig2);
        assert_eq!(call(7), 108);

        assert!(detach_all() >= 1);
        assert_eq!(call(7), 8);
    }
}
