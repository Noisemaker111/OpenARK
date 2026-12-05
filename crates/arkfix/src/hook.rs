//! Replacing a function of the running server with ours, keeping a way to call the
//! original. The server binary isn't position independent (it loads at 0x400000), so
//! addresses come straight from symxfer's map; each hook first checks the function's
//! first bytes, so a different server build is refused instead of corrupted.

use std::sync::Mutex;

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

fn rel32(from_next: usize, to: usize) -> Result<[u8; 4], String> {
    let d = to as i64 - from_next as i64;
    i32::try_from(d).map(i32::to_le_bytes).map_err(|_| format!("{to:#x} is out of a 32-bit jump from {from_next:#x}"))
}

/// Points the function at `addr` to `replacement` and returns the address that runs
/// the original.
///
/// # Safety
/// `addr` must be the start of a function whose first bytes are `prologue`, and
/// `replacement` must take the same arguments and return the same thing.
pub unsafe fn hook(addr: usize, prologue: &Prologue, replacement: usize) -> Result<usize, String> {
    let p = prologue.0;
    // SAFETY: the server's code is mapped and readable at these addresses.
    let have = unsafe { std::slice::from_raw_parts(addr as *const u8, p.len()) };
    if have != p {
        return Err(format!("unexpected code at {addr:#x} ({have:02x?}); a different server build"));
    }
    // The original: its first instructions, then a jump to the rest of it.
    let original = near_alloc(p.len() + 5)?;
    // Our replacement, reached from the patched function: jmp qword [rip+0]; dq target.
    let stub = near_alloc(14)?;
    // SAFETY: both blocks were just allocated, writable and executable.
    unsafe {
        std::ptr::copy_nonoverlapping(p.as_ptr(), original as *mut u8, p.len());
        *((original + p.len()) as *mut u8) = 0xe9;
        std::ptr::copy_nonoverlapping(rel32(original + p.len() + 5, addr + p.len())?.as_ptr(), (original + p.len() + 1) as *mut u8, 4);
        std::ptr::copy_nonoverlapping([0xff, 0x25, 0, 0, 0, 0].as_ptr(), stub as *mut u8, 6);
        std::ptr::copy_nonoverlapping(replacement.to_le_bytes().as_ptr(), (stub + 6) as *mut u8, 8);
    }
    let mut patch = vec![0x90u8; p.len()];
    patch[0] = 0xe9;
    patch[1..5].copy_from_slice(&rel32(addr + 5, stub)?);
    // SAFETY: making the function's first page(s) writable for the moment of the patch.
    unsafe {
        let page = addr & !0xfff;
        let len = (addr + p.len() - page + 0xfff) & !0xfff;
        if libc::mprotect(page as *mut _, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err(format!("mprotect at {addr:#x} failed"));
        }
        std::ptr::copy_nonoverlapping(patch.as_ptr(), addr as *mut u8, patch.len());
        libc::mprotect(page as *mut _, len, libc::PROT_READ | libc::PROT_EXEC);
    }
    Ok(original)
}

/// Like `hook`, when the copied prologue contains one 32-bit PC-relative displacement
/// (e.g. a `je rel32` at `rel_off..rel_off+4`) whose target must be relocated into the
/// trampoline.
pub unsafe fn hook_rel32(addr: usize, prologue: &Prologue, rel_off: usize, replacement: usize) -> Result<usize, String> {
    let p = prologue.0;
    if rel_off + 4 > p.len() {
        return Err("rel_off out of bounds".into());
    }
    let have = unsafe { std::slice::from_raw_parts(addr as *const u8, p.len()) };
    if have != p {
        return Err(format!("unexpected code at {addr:#x} ({have:02x?}); a different server build"));
    }
    let orig_rel = i32::from_le_bytes(p[rel_off..rel_off + 4].try_into().unwrap());
    let target = (addr + rel_off + 4).wrapping_add_signed(orig_rel as isize);

    let original = near_alloc(p.len() + 5)?;
    let stub = near_alloc(14)?;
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
        std::ptr::copy_nonoverlapping([0xff, 0x25, 0, 0, 0, 0].as_ptr(), stub as *mut u8, 6);
        std::ptr::copy_nonoverlapping(replacement.to_le_bytes().as_ptr(), (stub + 6) as *mut u8, 8);
    }
    let mut patch = vec![0x90u8; p.len()];
    patch[0] = 0xe9;
    patch[1..5].copy_from_slice(&rel32(addr + 5, stub)?);
    unsafe {
        let page = addr & !0xfff;
        let len = (addr + p.len() - page + 0xfff) & !0xfff;
        if libc::mprotect(page as *mut _, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err(format!("mprotect at {addr:#x} failed"));
        }
        std::ptr::copy_nonoverlapping(patch.as_ptr(), addr as *mut u8, patch.len());
        libc::mprotect(page as *mut _, len, libc::PROT_READ | libc::PROT_EXEC);
    }
    Ok(original)
}

/// Like `hook`, but for replacements that never call the original (e.g. a function whose
/// first bytes contain a relative jump). Verifies `expected` (at least 5 bytes) before
/// patching.
pub unsafe fn hook_replace(addr: usize, expected: &[u8], replacement: usize) -> Result<(), String> {
    if expected.len() < 5 {
        return Err("expected prologue must be at least 5 bytes".into());
    }
    // SAFETY: the server's code is mapped and readable at these addresses.
    let have = unsafe { std::slice::from_raw_parts(addr as *const u8, expected.len()) };
    if have != expected {
        return Err(format!("unexpected code at {addr:#x} ({have:02x?}); a different server build"));
    }
    let stub = near_alloc(14)?;
    // SAFETY: stub was just allocated writable and executable.
    unsafe {
        std::ptr::copy_nonoverlapping([0xff, 0x25, 0, 0, 0, 0].as_ptr(), stub as *mut u8, 6);
        std::ptr::copy_nonoverlapping(replacement.to_le_bytes().as_ptr(), (stub + 6) as *mut u8, 8);
    }
    let mut patch = vec![0x90u8; expected.len()];
    patch[0] = 0xe9;
    patch[1..5].copy_from_slice(&rel32(addr + 5, stub)?);
    // SAFETY: making the function's first page(s) writable for the moment of the patch.
    unsafe {
        let page = addr & !0xfff;
        let len = (addr + expected.len() - page + 0xfff) & !0xfff;
        if libc::mprotect(page as *mut _, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err(format!("mprotect at {addr:#x} failed"));
        }
        std::ptr::copy_nonoverlapping(patch.as_ptr(), addr as *mut u8, patch.len());
        libc::mprotect(page as *mut _, len, libc::PROT_READ | libc::PROT_EXEC);
    }
    Ok(())
}
