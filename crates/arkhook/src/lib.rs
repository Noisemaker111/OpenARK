#![cfg(target_os = "linux")]
//! Replacing a function of the running server with ours, keeping a way to call the
//! original. The server binary isn't position independent (it loads at 0x400000), so
//! addresses come straight from symxfer's map; each hook first checks the function's
//! first bytes, so a different server build is refused instead of corrupted.
//!
//! Every hook jumps through an 8-byte aligned indirect jump stub (`nop; nop; jmp [rip+0];
//! dq target`), so hot-swapping `libarkfix.so` redirects or unhooks any function with a
//! single atomic 8-byte store — never rewriting live `.text` while worker threads run.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Bytes the hook takes over at the start of a function: whole instructions, at least 5,
/// none of them relative to the instruction pointer (they are copied elsewhere to run).
pub struct Prologue(pub &'static [u8]);

/// Executable memory within 2 GB of the server's code, for jump stubs and the copied
/// first instructions. The library itself loads far above, out of a 32-bit jump's reach.
struct Near {
    at: usize,
    left: usize,
}

static NEAR: Mutex<Option<Near>> = Mutex::new(None);

fn near_alloc(len: usize) -> Result<usize, String> {
    let mut g = NEAR.lock().unwrap();
    if g.as_ref().is_none_or(|n| n.left < len) {
        let page = 1 << 16;
        let mut hint = 0x1800_0000usize;
        let at = loop {
            if hint >= 0x7000_0000 {
                return Err("no free memory near the server's code".into());
            }
            // SAFETY: an anonymous mapping that doesn't replace anything.
            let p = unsafe {
                libc::mmap(hint as *mut _, page, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE, -1, 0)
            };
            if p != libc::MAP_FAILED {
                break p as usize;
            }
            hint += page;
        };
        *g = Some(Near { at, left: page });
    }
    let n = g.as_mut().unwrap();
    let p = n.at;
    n.at += len;
    n.left -= len;
    Ok(p)
}

/// Allocates an 8-byte aligned indirect jump stub:
///   +0: 90 90                (nop; nop)
///   +2: ff 25 00 00 00 00    (jmp qword ptr [rip + 0])
///   +8: <8-byte aligned target pointer>
/// Returns `(stub_entry, target_slot)`.
fn alloc_aligned_stub(initial_target: usize) -> Result<(usize, usize), String> {
    let raw = near_alloc(24)?;
    let stub = (raw + 7) & !7;
    let target_slot = stub + 8;
    // SAFETY: freshly allocated writable+executable memory, 8-byte aligned.
    unsafe {
        std::ptr::copy_nonoverlapping([0x90, 0x90, 0xff, 0x25, 0, 0, 0, 0].as_ptr(), stub as *mut u8, 8);
        (*(target_slot as *const AtomicUsize)).store(initial_target, Ordering::Release);
    }
    Ok((stub, target_slot))
}

#[inline]
unsafe fn set_target(target_slot: usize, target: usize) {
    unsafe { (*(target_slot as *const AtomicUsize)).store(target, Ordering::Release) };
}

fn rel32(from_next: usize, to: usize) -> Result<[u8; 4], String> {
    let d = to as i64 - from_next as i64;
    i32::try_from(d).map(i32::to_le_bytes).map_err(|_| format!("{to:#x} is out of a 32-bit jump from {from_next:#x}"))
}

unsafe fn patch_jmp_stub(addr: usize, patch_len: usize, stub: usize) -> Result<(), String> {
    let mut patch = vec![0x90u8; patch_len];
    patch[0] = 0xe9;
    patch[1..5].copy_from_slice(&rel32(addr + 5, stub)?);
    // SAFETY: making the function's first page(s) writable for the moment of the patch.
    unsafe {
        let page = addr & !0xfff;
        let len = (addr + patch_len - page + 0xfff) & !0xfff;
        if libc::mprotect(page as *mut _, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err(format!("mprotect at {addr:#x} failed"));
        }
        std::ptr::copy_nonoverlapping(patch.as_ptr(), addr as *mut u8, patch.len());
        libc::mprotect(page as *mut _, len, libc::PROT_READ | libc::PROT_EXEC);
    }
    Ok(())
}

/// Process-wide record of every patched function so hot-swapped library generations reuse
/// the original trampoline and swap or detach hooks with a single atomic 8-byte store.
struct HookEntry {
    prologue: Vec<u8>,
    original: usize, // 0 for hook_replace
    target_slot: usize,
    tap_stub: usize, // 0 unless hook_tap
    tap_slot: usize,
    tap_kind: u32,
}

static REGISTRY: Mutex<Option<HashMap<usize, HookEntry>>> = Mutex::new(None);

fn with_registry<R>(f: impl FnOnce(&mut HashMap<usize, HookEntry>) -> R) -> R {
    let mut g = REGISTRY.lock().unwrap();
    f(g.get_or_insert_with(HashMap::new))
}

/// Resets every registered hook that has an `original` trampoline back to `original` via
/// an atomic 8-byte store (used before activating a newly hot-swapped `libarkfix.so` so
/// any hook removed in the new build stays cleanly unpatched).
pub fn detach_all() -> usize {
    with_registry(|map| {
        let mut count = 0;
        for entry in map.values() {
            if entry.original != 0 {
                unsafe { set_target(entry.target_slot, entry.original) };
                count += 1;
            }
        }
        count
    })
}

/// Points the function at `addr` to `replacement` and returns the address that runs
/// the original. Re-hooking an address already in this process's registry reuses the
/// original trampoline and swaps the stub target atomically.
///
/// # Safety
/// `addr` must be the start of a function whose first bytes are `prologue`, and
/// `replacement` must take the same arguments and return the same thing.
pub unsafe fn hook(addr: usize, prologue: &Prologue, replacement: usize) -> Result<usize, String> {
    unsafe { hook_bytes(addr, prologue.0, replacement) }
}

/// Like `hook`, taking a runtime byte slice and an optional `AtomicUsize` slot where
/// `original` is published (Release) strictly BEFORE the stub target switches to `replacement`.
pub unsafe fn hook_bytes_into(addr: usize, p: &[u8], replacement: usize, orig_slot: *const AtomicUsize) -> Result<usize, String> {
    if p.len() < 5 {
        return Err("prologue must be at least 5 bytes".into());
    }
    with_registry(|map| {
        if let Some(entry) = map.get(&addr) {
            if entry.prologue != p {
                return Err(format!("prologue mismatch re-hooking {addr:#x}"));
            }
            if entry.original == 0 {
                return Err(format!("{addr:#x} was installed with hook_replace, has no original"));
            }
            unsafe {
                if !orig_slot.is_null() {
                    (*orig_slot).store(entry.original, Ordering::Release);
                }
                set_target(entry.target_slot, replacement);
            }
            return Ok(entry.original);
        }
        // SAFETY: the server's code is mapped and readable at these addresses.
        let have = unsafe { std::slice::from_raw_parts(addr as *const u8, p.len()) };
        if have != p {
            return Err(format!("unexpected code at {addr:#x} ({have:02x?}); a different server build"));
        }
        // The original: its first instructions, then a jump to the rest of it.
        let original = near_alloc(p.len() + 5)?;
        let (stub, target_slot) = alloc_aligned_stub(replacement)?;
        // SAFETY: original was just allocated, writable and executable.
        unsafe {
            std::ptr::copy_nonoverlapping(p.as_ptr(), original as *mut u8, p.len());
            *((original + p.len()) as *mut u8) = 0xe9;
            std::ptr::copy_nonoverlapping(rel32(original + p.len() + 5, addr + p.len())?.as_ptr(), (original + p.len() + 1) as *mut u8, 4);
            if !orig_slot.is_null() {
                (*orig_slot).store(original, Ordering::Release);
            }
        }
        unsafe { patch_jmp_stub(addr, p.len(), stub)? };
        map.insert(
            addr,
            HookEntry { prologue: p.to_vec(), original, target_slot, tap_stub: 0, tap_slot: 0, tap_kind: 0 },
        );
        Ok(original)
    })
}

/// Like `hook`, taking a runtime byte slice (for C-ABI hot-swap callers).
pub unsafe fn hook_bytes(addr: usize, p: &[u8], replacement: usize) -> Result<usize, String> {
    unsafe { hook_bytes_into(addr, p, replacement, std::ptr::null()) }
}

/// Every argument register at a tapped function's entry, as the tap stub saved them; the
/// function's stack arguments start at `stack`.
#[repr(C)]
pub struct Regs {
    pub xmm: [[f32; 4]; 8],
    _pad: u64,
    pub r9: usize,
    pub r8: usize,
    pub rcx: usize,
    pub rdx: usize,
    pub rsi: usize,
    pub rdi: usize,
    pub ret: usize,
    pub stack: [usize; 4],
}

fn build_tap_stub(kind: u32, tap: extern "C" fn(*const Regs, u32), original: usize) -> Result<(usize, usize, usize), String> {
    let mut code: Vec<u8> = vec![0x57, 0x56, 0x52, 0x51, 0x41, 0x50, 0x41, 0x51]; // push rdi rsi rdx rcx r8 r9
    code.extend([0x48, 0x81, 0xec, 0x88, 0, 0, 0]); // sub rsp, 0x88 (keeps the call 16-byte aligned)
    for n in 0..8u8 {
        code.extend([0xf3, 0x0f, 0x7f, 0x44 | (n << 3), 0x24, n * 16]); // movdqu [rsp+16n], xmmN
    }
    code.extend([0x48, 0x89, 0xe7]); // mov rdi, rsp
    code.push(0xbe); // mov esi, kind
    code.extend(kind.to_le_bytes());
    let call_at = code.len();
    code.extend([0xff, 0x15, 0, 0, 0, 0]); // call [rip+tap]
    for n in 0..8u8 {
        code.extend([0xf3, 0x0f, 0x6f, 0x44 | (n << 3), 0x24, n * 16]); // movdqu xmmN, [rsp+16n]
    }
    code.extend([0x48, 0x81, 0xc4, 0x88, 0, 0, 0]); // add rsp, 0x88
    code.extend([0x41, 0x59, 0x41, 0x58, 0x59, 0x5a, 0x5e, 0x5f]); // pop r9 r8 rcx rdx rsi rdi
    let jmp_at = code.len();
    code.extend([0xff, 0x25, 0, 0, 0, 0]); // jmp [rip+original]
    while code.len() % 8 != 0 {
        code.push(0xcc);
    }
    let tap_off = code.len();
    code.extend((tap as usize).to_le_bytes());
    let orig_off = code.len();
    code.extend(original.to_le_bytes());
    code[call_at + 2..call_at + 6].copy_from_slice(&((tap_off - (call_at + 6)) as i32).to_le_bytes());
    code[jmp_at + 2..jmp_at + 6].copy_from_slice(&((orig_off - (jmp_at + 6)) as i32).to_le_bytes());
    let raw = near_alloc(code.len() + 8)?;
    let stub = (raw + 7) & !7;
    // SAFETY: freshly allocated executable memory, not yet reachable from any code.
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len()) };
    Ok((stub, stub + tap_off, stub + orig_off))
}

/// Runs `tap(regs, kind)` at the start of the function at `addr`, then the function
/// itself with every argument register and the stack exactly as its caller left them, so
/// the tap needs no knowledge of the function's signature to leave it unchanged.
///
/// # Safety
/// As `hook`; `tap` must not unwind.
pub unsafe fn hook_tap(addr: usize, prologue: &Prologue, kind: u32, tap: extern "C" fn(*const Regs, u32)) -> Result<(), String> {
    unsafe { hook_tap_bytes(addr, prologue.0, kind, tap) }
}

/// Like `hook_tap`, taking a runtime byte slice (for C-ABI hot-swap callers).
pub unsafe fn hook_tap_bytes(addr: usize, p: &[u8], kind: u32, tap: extern "C" fn(*const Regs, u32)) -> Result<(), String> {
    if p.len() < 5 {
        return Err("prologue must be at least 5 bytes".into());
    }
    with_registry(|map| {
        if let Some(entry) = map.get_mut(&addr) {
            if entry.prologue != p {
                return Err(format!("prologue mismatch re-hooking tap {addr:#x}"));
            }
            if entry.original == 0 {
                return Err(format!("{addr:#x} has no original trampoline"));
            }
            if entry.tap_stub != 0 && entry.tap_kind == kind {
                unsafe {
                    set_target(entry.tap_slot, tap as usize);
                    set_target(entry.target_slot, entry.tap_stub);
                }
            } else {
                let (tap_stub, tap_slot, _) = build_tap_stub(kind, tap, entry.original)?;
                unsafe { set_target(entry.target_slot, tap_stub) };
                entry.tap_stub = tap_stub;
                entry.tap_slot = tap_slot;
                entry.tap_kind = kind;
            }
            return Ok(());
        }
        let have = unsafe { std::slice::from_raw_parts(addr as *const u8, p.len()) };
        if have != p {
            return Err(format!("unexpected code at {addr:#x} ({have:02x?}); a different server build"));
        }
        let original = near_alloc(p.len() + 5)?;
        unsafe {
            std::ptr::copy_nonoverlapping(p.as_ptr(), original as *mut u8, p.len());
            *((original + p.len()) as *mut u8) = 0xe9;
            std::ptr::copy_nonoverlapping(rel32(original + p.len() + 5, addr + p.len())?.as_ptr(), (original + p.len() + 1) as *mut u8, 4);
        }
        let (tap_stub, tap_slot, _) = build_tap_stub(kind, tap, original)?;
        let (stub, target_slot) = alloc_aligned_stub(tap_stub)?;
        unsafe { patch_jmp_stub(addr, p.len(), stub)? };
        map.insert(
            addr,
            HookEntry { prologue: p.to_vec(), original, target_slot, tap_stub, tap_slot, tap_kind: kind },
        );
        Ok(())
    })
}

/// Like `hook`, when the copied prologue contains one 32-bit PC-relative displacement
/// (e.g. a `je rel32` at `rel_off..rel_off+4`) whose target must be relocated into the
/// trampoline.
pub unsafe fn hook_rel32(addr: usize, prologue: &Prologue, rel_off: usize, replacement: usize) -> Result<usize, String> {
    unsafe { hook_rel32_bytes(addr, prologue.0, rel_off, replacement) }
}

/// Like `hook_rel32`, publishing `original` into `orig_slot` strictly before switching the stub.
pub unsafe fn hook_rel32_bytes_into(addr: usize, p: &[u8], rel_off: usize, replacement: usize, orig_slot: *const AtomicUsize) -> Result<usize, String> {
    if rel_off + 4 > p.len() || p.len() < 5 {
        return Err("rel_off out of bounds".into());
    }
    with_registry(|map| {
        if let Some(entry) = map.get(&addr) {
            if entry.prologue != p {
                return Err(format!("prologue mismatch re-hooking {addr:#x}"));
            }
            if entry.original == 0 {
                return Err(format!("{addr:#x} has no original trampoline"));
            }
            unsafe {
                if !orig_slot.is_null() {
                    (*orig_slot).store(entry.original, Ordering::Release);
                }
                set_target(entry.target_slot, replacement);
            }
            return Ok(entry.original);
        }
        let have = unsafe { std::slice::from_raw_parts(addr as *const u8, p.len()) };
        if have != p {
            return Err(format!("unexpected code at {addr:#x} ({have:02x?}); a different server build"));
        }
        let orig_rel = i32::from_le_bytes(p[rel_off..rel_off + 4].try_into().unwrap());
        let target = (addr + rel_off + 4).wrapping_add_signed(orig_rel as isize);

        let original = near_alloc(p.len() + 5)?;
        let (stub, target_slot) = alloc_aligned_stub(replacement)?;
        let new_rel = rel32(original + rel_off + 4, target)?;
        unsafe {
            std::ptr::copy_nonoverlapping(p.as_ptr(), original as *mut u8, p.len());
            std::ptr::copy_nonoverlapping(new_rel.as_ptr(), (original + rel_off) as *mut u8, 4);
            *((original + p.len()) as *mut u8) = 0xe9;
            std::ptr::copy_nonoverlapping(
                rel32(original + p.len() + 5, addr + p.len())?.as_ptr(),
                (original + p.len() + 1) as *mut u8,
                4,
            );
            if !orig_slot.is_null() {
                (*orig_slot).store(original, Ordering::Release);
            }
        }
        unsafe { patch_jmp_stub(addr, p.len(), stub)? };
        map.insert(
            addr,
            HookEntry { prologue: p.to_vec(), original, target_slot, tap_stub: 0, tap_slot: 0, tap_kind: 0 },
        );
        Ok(original)
    })
}

/// Like `hook_rel32`, taking a runtime byte slice (for C-ABI hot-swap callers).
pub unsafe fn hook_rel32_bytes(addr: usize, p: &[u8], rel_off: usize, replacement: usize) -> Result<usize, String> {
    unsafe { hook_rel32_bytes_into(addr, p, rel_off, replacement, std::ptr::null()) }
}

/// Like `hook`, but for replacements that never call the original (e.g. a function whose
/// first bytes contain a relative jump). Verifies `expected` (at least 5 bytes) before
/// patching.
pub unsafe fn hook_replace(addr: usize, expected: &[u8], replacement: usize) -> Result<(), String> {
    if expected.len() < 5 {
        return Err("expected prologue must be at least 5 bytes".into());
    }
    with_registry(|map| {
        if let Some(entry) = map.get(&addr) {
            if entry.prologue != expected {
                return Err(format!("prologue mismatch re-hooking {addr:#x}"));
            }
            unsafe { set_target(entry.target_slot, replacement) };
            return Ok(());
        }
        // SAFETY: the server's code is mapped and readable at these addresses.
        let have = unsafe { std::slice::from_raw_parts(addr as *const u8, expected.len()) };
        if have != expected {
            return Err(format!("unexpected code at {addr:#x} ({have:02x?}); a different server build"));
        }
        let (stub, target_slot) = alloc_aligned_stub(replacement)?;
        unsafe { patch_jmp_stub(addr, expected.len(), stub)? };
        map.insert(
            addr,
            HookEntry { prologue: expected.to_vec(), original: 0, target_slot, tap_stub: 0, tap_slot: 0, tap_kind: 0 },
        );
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    static ORIG_FN: AtomicUsize = AtomicUsize::new(0);
    static TAP_HITS: AtomicUsize = AtomicUsize::new(0);
    static TAP_LAST_RDI: AtomicUsize = AtomicUsize::new(0);
    static TAP_LAST_KIND: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn add_v1(x: i32) -> i32 {
        let orig: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_FN.load(Ordering::Relaxed)) };
        orig(x) + 10
    }

    extern "C" fn add_v2(x: i32) -> i32 {
        let orig: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(ORIG_FN.load(Ordering::Relaxed)) };
        orig(x) + 100
    }

    extern "C" fn on_tap(regs: *const Regs, kind: u32) {
        TAP_HITS.fetch_add(1, Ordering::Relaxed);
        TAP_LAST_RDI.store(unsafe { (*regs).rdi }, Ordering::Relaxed);
        TAP_LAST_KIND.store(kind as usize, Ordering::Relaxed);
    }

    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static NEXT_TEST_PAGE: AtomicUsize = AtomicUsize::new(0x1600_0000);

    /// Maps a tiny x86-64 function on its own separate page (just like the server binary's
    /// `.text` sits on separate pages from `near_alloc`'s RWX stub pool).
    fn make_near_fn(code: &[u8]) -> usize {
        loop {
            let hint = NEXT_TEST_PAGE.fetch_add(0x10000, Ordering::Relaxed);
            let p = unsafe {
                libc::mmap(
                    hint as *mut _,
                    4096,
                    libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE,
                    -1,
                    0,
                )
            };
            if p != libc::MAP_FAILED {
                unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), p as *mut u8, code.len()) };
                return p as usize;
            }
        }
    }

    #[test]
    fn hook_swap_detach_reattach_works_atomically() {
        let _g = TEST_LOCK.lock().unwrap();
        // 55 48 89 e5 90  | 8d 47 01 | 5d | c3
        const CODE: [u8; 10] = [0x55, 0x48, 0x89, 0xe5, 0x90, 0x8d, 0x47, 0x01, 0x5d, 0xc3];
        let fn_addr = make_near_fn(&CODE);
        let call: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(fn_addr) };
        assert_eq!(call(5), 6);

        let orig1 = unsafe { hook_bytes(fn_addr, &CODE[..5], add_v1 as *const () as usize) }.unwrap();
        ORIG_FN.store(orig1, Ordering::Release);
        assert_eq!(call(5), 16);

        // Hot-swap to v2 without touching fn_addr's bytes.
        let orig2 = unsafe { hook_bytes(fn_addr, &CODE[..5], add_v2 as *const () as usize) }.unwrap();
        assert_eq!(orig1, orig2);
        assert_eq!(call(5), 106);

        // Detach restores original behavior immediately.
        assert!(detach_all() >= 1);
        assert_eq!(call(5), 6);

        // Re-attach v1 works cleanly after detach.
        let orig3 = unsafe { hook_bytes(fn_addr, &CODE[..5], add_v1 as *const () as usize) }.unwrap();
        assert_eq!(orig1, orig3);
        assert_eq!(call(5), 16);
    }

    #[test]
    fn hook_tap_swap_and_detach_preserves_args_and_return() {
        let _g = TEST_LOCK.lock().unwrap();
        const CODE: [u8; 10] = [0x55, 0x48, 0x89, 0xe5, 0x90, 0x8d, 0x47, 0x07, 0x5d, 0xc3];
        let fn_addr = make_near_fn(&CODE);
        let call: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(fn_addr) };
        assert_eq!(call(10), 17);

        TAP_HITS.store(0, Ordering::Relaxed);
        unsafe { hook_tap_bytes(fn_addr, &CODE[..5], 42, on_tap) }.unwrap();
        assert_eq!(call(10), 17);
        assert_eq!(TAP_HITS.load(Ordering::Relaxed), 1);
        assert_eq!(TAP_LAST_RDI.load(Ordering::Relaxed), 10);
        assert_eq!(TAP_LAST_KIND.load(Ordering::Relaxed), 42);

        // Detach bypasses the tap.
        detach_all();
        assert_eq!(call(10), 17);
        assert_eq!(TAP_HITS.load(Ordering::Relaxed), 1);

        // Re-attach with a different kind updates cleanly.
        unsafe { hook_tap_bytes(fn_addr, &CODE[..5], 99, on_tap) }.unwrap();
        assert_eq!(call(12), 19);
        assert_eq!(TAP_HITS.load(Ordering::Relaxed), 2);
        assert_eq!(TAP_LAST_RDI.load(Ordering::Relaxed), 12);
        assert_eq!(TAP_LAST_KIND.load(Ordering::Relaxed), 99);
    }
}
