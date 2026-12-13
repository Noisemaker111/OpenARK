//! Hook registry tests: hot-swap retargeting, detaching, and the gapless handover.

use super::*;

static ORIG_DETOUR: AtomicUsize = AtomicUsize::new(0);
static ORIG_RIP: AtomicUsize = AtomicUsize::new(0);
static ORIG_VT: AtomicUsize = AtomicUsize::new(0);
static ORIG_HANDOVER_VT: AtomicUsize = AtomicUsize::new(0);
static ORIG_HANDOVER_DETOUR: AtomicUsize = AtomicUsize::new(0);
/// `detach_all` and handovers act on every registry entry; serialize the tests that hook.
static REGISTRY_TEST_LOCK: Mutex<()> = Mutex::new(());

fn registry_guard() -> std::sync::MutexGuard<'static, ()> {
    REGISTRY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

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
    let _g = registry_guard();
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
    let _g = registry_guard();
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
    let _g = registry_guard();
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

extern "system" fn handover_vt_old(x: i32) -> i32 {
    let orig: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_HANDOVER_VT.load(Ordering::Acquire)) };
    orig(x) + 1_000
}

extern "system" fn handover_vt_new(x: i32) -> i32 {
    let orig: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_HANDOVER_VT.load(Ordering::Acquire)) };
    orig(x) + 2_000
}

extern "system" fn handover_detour_old(x: i32) -> i32 {
    let orig: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_HANDOVER_DETOUR.load(Ordering::Acquire)) };
    orig(x) + 50
}

/// The Dec 13 Tiny crash: during the new generation's activation, a hook (the stream VFS on
/// `FWindowsPlatformFile`) called from another thread must never land on the game's original
/// code. It stays on the outgoing generation until the incoming one re-hooks it; hooks the
/// new generation drops are detached only after its activation finished.
#[test]
fn handover_keeps_every_hook_live_until_the_new_generation_rehooks_it() {
    let _g = registry_guard();
    // VFS-like vtable slot (game original: x * 2).
    let mut vt: [usize; 2] = [0, vt_orig as *const () as usize];
    let vt_addr = vt.as_mut_ptr() as usize;
    let call_slot = |t: &[usize; 2], x: i32| -> i32 {
        let f: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(t[1]) };
        f(x)
    };
    // Detour target the new generation no longer hooks (game original: x + 1).
    let mut code = [0x90u8; 20];
    code[14..18].copy_from_slice(&[0x8d, 0x41, 0x01, 0xc3]); // lea eax, [rcx + 1]; ret
    let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
    assert!(!page.is_null());
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
        FlushInstructionCache(GetCurrentProcess(), page.cast(), code.len());
    }
    let detoured: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(page) };

    unsafe {
        hook_vtable(vt_addr, 2, vt_orig as *const () as usize, handover_vt_old as *const () as usize, &ORIG_HANDOVER_VT).unwrap();
        hook_detour(page as usize, &code[..14], handover_detour_old as *const () as usize, &ORIG_HANDOVER_DETOUR).unwrap();
    }
    assert_eq!(call_slot(&vt, 7), 1_014);
    assert_eq!(detoured(5), 56);

    begin_handover();
    // Activation in progress: other threads still reach the outgoing generation, never the
    // original (the old `detach_all`-first swap returned 14 and 6 here).
    assert_eq!(call_slot(&vt, 7), 1_014);
    assert_eq!(detoured(5), 56);

    unsafe { hook_vtable(vt_addr, 2, vt_orig as *const () as usize, handover_vt_new as *const () as usize, &ORIG_HANDOVER_VT).unwrap() };
    assert_eq!(call_slot(&vt, 7), 2_014);
    assert_eq!(detoured(5), 56, "not yet re-hooked: still the outgoing generation");

    // Earlier tests leave their (detached) entries in the process-wide registry: count >= 1.
    assert!(finish_handover() >= 1, "the dropped detour detaches");
    assert_eq!(call_slot(&vt, 7), 2_014);
    assert_eq!(detoured(5), 6);

    detach_all();
    assert_eq!(call_slot(&vt, 7), 14);
}

extern "system" fn replace_old(x: i32) -> i32 {
    x + 300
}

extern "system" fn replace_new(x: i32) -> i32 {
    x + 400
}

/// `hook_replace` sites keep the loader's jmp during a handover (old `detach_all` restored the
/// bytes). A payload that reads its expected bytes live gets the jmp and must still re-hook;
/// a site nobody re-hooks gets its original bytes back at `finish_handover`.
#[test]
fn handover_rehooks_replace_from_live_bytes_and_restores_unclaimed_sites() {
    let _g = registry_guard();
    let mut code = [0x90u8; 20];
    code[14..18].copy_from_slice(&[0x8d, 0x41, 0x01, 0xc3]); // lea eax, [rcx + 1]; ret
    let page = unsafe { VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as *mut u8;
    assert!(!page.is_null());
    let (a, b) = (page as usize, page as usize + 64);
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
        std::ptr::copy_nonoverlapping(code.as_ptr(), page.add(64), code.len());
        FlushInstructionCache(GetCurrentProcess(), page.cast(), 128);
    }
    let fa: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(a) };
    let fb: extern "system" fn(i32) -> i32 = unsafe { std::mem::transmute(b) };
    unsafe {
        hook_replace(a, &code[..14], replace_old as *const () as usize).unwrap();
        hook_replace(b, &code[..14], replace_old as *const () as usize).unwrap();
    }
    assert_eq!((fa(1), fb(1)), (301, 301));

    begin_handover();
    assert_eq!((fa(1), fb(1)), (301, 301), "replaced sites stay live during activation");
    let live: Vec<u8> = unsafe { std::slice::from_raw_parts(a as *const u8, 14) }.to_vec();
    assert_ne!(live, code[..14], "site still holds the loader jmp");
    unsafe { hook_replace(a, &live, replace_new as *const () as usize) }.unwrap();
    assert!(unsafe { hook_replace(a, &[0xCCu8; 14], replace_new as *const () as usize) }.is_err());
    assert_eq!(fa(1), 401);

    finish_handover();
    assert_eq!((fa(1), fb(1)), (401, 2), "unclaimed site restored to the game's bytes");
    detach_all();
    assert_eq!(fa(1), 2);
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
