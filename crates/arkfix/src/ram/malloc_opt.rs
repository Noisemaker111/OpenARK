//! Zero-header direct `jemalloc` replacement for `FMallocAnsi` + `ArkCas` pointer guard.
//!
//! Stock `FMallocAnsi::Malloc` allocates `count + alignment + 16` (24–32+ bytes wasted on EVERY
//! allocation in `ShooterGameServer`!) and `FMallocAnsi::Realloc` always does `Malloc + memcpy + Free`.
//! Under `libjemalloc.so.2`, `malloc`/`posix_memalign`/`realloc`/`free` natively satisfy UE4's
//! alignment contract (`>=16` bytes -> 16-byte aligned, `<16` -> 8-byte aligned) with 0 header bytes
//! and true in-place `realloc`, AND give us a 2-instruction `is_cas_ptr(ptr)` guard so any
//! `ArkCas` file-backed buffer can be safely passed to `FMemory::Free` or `FMemory::Realloc`.
use super::cas;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

const GMALLOC_PTR: usize = 0x59208c8;
const ANSI_MALLOC_ADDR: usize = 0x1b54180;
const ANSI_MALLOC_PROLOGUE: [u8; 12] = [0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50, 0x41, 0x89];
const ANSI_REALLOC_ADDR: usize = 0x1b54200;
const ANSI_REALLOC_PROLOGUE: [u8; 12] = [0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
const ANSI_FREE_ADDR: usize = 0x1b542e0;
const ANSI_FREE_PROLOGUE: [u8; 12] = [0x48, 0x85, 0xf6, 0x74, 0x09, 0x48, 0x8b, 0x7e, 0xf8, 0xe9, 0xb2, 0x37];

/// Exported by gen 1 so hot-swapped generations know whether `FMallocAnsi` has the zero-header + CAS guard.
#[unsafe(no_mangle)]
pub static arkfix_zero_header_active: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn malloc_usable_size(ptr: *mut c_void) -> usize;
}

/// True when the running process booted with gen-1 zero-header `FMallocAnsi` (safe for `ArkCas` pointers).
pub fn is_cas_free_safe() -> bool {
    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"arkfix_zero_header_active".as_ptr()) };
    if !sym.is_null() {
        unsafe { (*(sym as *const AtomicBool)).load(Ordering::Acquire) }
    } else {
        arkfix_zero_header_active.load(Ordering::Acquire)
    }
}

#[inline]
pub fn effective_alignment(count: usize, alignment: u32) -> usize {
    let default_align = if count >= 16 { 16usize } else { 8usize };
    let a = (alignment as usize).max(default_align);
    if a.is_power_of_two() { a } else { a.next_power_of_two() }
}

pub unsafe extern "C" fn fast_ansi_malloc(_this: usize, count: usize, alignment: u32) -> *mut u8 {
    let sz = count.max(1);
    let align = effective_alignment(count, alignment);
    if align <= 16 {
        // jemalloc guarantees 16-byte alignment for sizes >= 16 and 8-byte alignment for sizes >= 8.
        let p = unsafe { libc::malloc(sz) } as *mut u8;
        if !p.is_null() && ((p as usize) & (align - 1)) == 0 {
            return p;
        }
        if !p.is_null() {
            unsafe { libc::free(p as *mut c_void) };
        }
    }
    let mut out: *mut c_void = std::ptr::null_mut();
    let rc = unsafe { libc::posix_memalign(&mut out, align.max(std::mem::size_of::<usize>()), sz) };
    if rc == 0 { out as *mut u8 } else { std::ptr::null_mut() }
}

pub unsafe extern "C" fn fast_ansi_free(_this: usize, ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    if cas::is_cas_ptr(ptr as usize) {
        return;
    }
    unsafe { libc::free(ptr as *mut c_void) };
}

pub unsafe extern "C" fn fast_ansi_realloc(this: usize, ptr: *mut u8, count: usize, alignment: u32) -> *mut u8 {
    if count == 0 {
        unsafe { fast_ansi_free(this, ptr) };
        return std::ptr::null_mut();
    }
    if ptr.is_null() {
        return unsafe { fast_ansi_malloc(this, count, alignment) };
    }
    if cas::is_cas_ptr(ptr as usize) {
        let old_len = unsafe { cas::alloc_size(ptr as usize) }.unwrap_or(0);
        let new_ptr = unsafe { fast_ansi_malloc(this, count, alignment) };
        if !new_ptr.is_null() && old_len > 0 {
            unsafe { std::ptr::copy_nonoverlapping(ptr, new_ptr, old_len.min(count)) };
        }
        return new_ptr;
    }
    let align = effective_alignment(count, alignment);
    if align <= 16 {
        let new_ptr = unsafe { libc::realloc(ptr as *mut c_void, count) } as *mut u8;
        if !new_ptr.is_null() && ((new_ptr as usize) & (align - 1)) == 0 {
            return new_ptr;
        }
        if !new_ptr.is_null() {
            // Fallback for rare sub-16-byte allocation growing across alignment boundary on non-jemalloc libc.
            let copy_len = unsafe { malloc_usable_size(new_ptr as *mut c_void) }.min(count);
            let aligned = unsafe { fast_ansi_malloc(this, count, align as u32) };
            if !aligned.is_null() {
                unsafe {
                    std::ptr::copy_nonoverlapping(new_ptr, aligned, copy_len);
                    libc::free(new_ptr as *mut c_void);
                }
            }
            return aligned;
        }
        return std::ptr::null_mut();
    }
    let old_usable = unsafe { malloc_usable_size(ptr as *mut c_void) };
    let new_ptr = unsafe { fast_ansi_malloc(this, count, align as u32) };
    if !new_ptr.is_null() {
        let copy_len = old_usable.min(count);
        if copy_len > 0 {
            unsafe { std::ptr::copy_nonoverlapping(ptr, new_ptr, copy_len) };
        }
        unsafe { libc::free(ptr as *mut c_void) };
    }
    new_ptr
}

/// Writes a permanent 12-byte `movabs rax, target; jmp rax` jump directly into `addr`.
unsafe fn patch_jmp12_permanent(addr: usize, expected: &[u8; 12], target: usize) -> Result<(), &'static str> {
    let cur = unsafe { std::slice::from_raw_parts(addr as *const u8, 12) };
    let mut patch = [0u8; 12];
    patch[0..2].copy_from_slice(&[0x48, 0xb8]); // movabs rax, imm64
    patch[2..10].copy_from_slice(&(target as u64).to_le_bytes());
    patch[10..12].copy_from_slice(&[0xff, 0xe0]); // jmp rax
    if cur == patch {
        return Ok(());
    }
    if cur != expected {
        return Err("FMallocAnsi prologue bytes do not match");
    }
    let page = addr & !4095;
    let end = (addr + 12 + 4095) & !4095;
    let len = end - page;
    unsafe {
        if libc::mprotect(page as *mut c_void, len, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) != 0 {
            return Err("mprotect RWX failed");
        }
        std::ptr::copy_nonoverlapping(patch.as_ptr(), addr as *mut u8, 12);
        libc::mprotect(page as *mut c_void, len, libc::PROT_READ | libc::PROT_EXEC);
    }
    Ok(())
}

/// Called ONCE during gen-1 `.init_array` BEFORE `GMalloc` is constructed.
/// Never runs during hot-swap (gen 1 owns the process allocator ABI permanently).
pub fn install_once_at_boot() {
    if std::env::var("ARKFIX_ZERO_HEADER_MALLOC")
        .ok()
        .is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("false"))
    {
        eprintln!("arkfix: ram/malloc_opt disabled by ARKFIX_ZERO_HEADER_MALLOC=0");
        return;
    }
    // Safety invariant: refuse to replace FMallocAnsi if GMalloc was already initialized.
    let gmalloc = unsafe { *(GMALLOC_PTR as *const usize) };
    if gmalloc != 0 {
        eprintln!("arkfix: ram/malloc_opt skipped (GMalloc already initialized at {gmalloc:#x})");
        return;
    }
    let res = unsafe {
        patch_jmp12_permanent(ANSI_MALLOC_ADDR, &ANSI_MALLOC_PROLOGUE, fast_ansi_malloc as *const () as usize)
            .and_then(|()| patch_jmp12_permanent(ANSI_REALLOC_ADDR, &ANSI_REALLOC_PROLOGUE, fast_ansi_realloc as *const () as usize))
            .and_then(|()| patch_jmp12_permanent(ANSI_FREE_ADDR, &ANSI_FREE_PROLOGUE, fast_ansi_free as *const () as usize))
    };
    match res {
        Ok(()) => {
            arkfix_zero_header_active.store(true, Ordering::Release);
            eprintln!("arkfix: ram/malloc_opt zero-header jemalloc FMallocAnsi + ArkCas guard active");
        }
        Err(e) => {
            eprintln!("arkfix: ram/malloc_opt skipped: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_ansi_respects_all_alignments_and_preserves_data_on_realloc() {
        for &align in &[0u32, 8, 16, 32, 64, 128] {
            let p = unsafe { fast_ansi_malloc(0, 100, align) };
            assert!(!p.is_null());
            let eff = effective_alignment(100, align);
            assert_eq!((p as usize) & (eff - 1), 0, "align={align} eff={eff}");
            unsafe {
                for i in 0..100usize {
                    *p.add(i) = (i as u8).wrapping_mul(7);
                }
            }
            let p2 = unsafe { fast_ansi_realloc(0, p, 400, align) };
            assert!(!p2.is_null());
            assert_eq!((p2 as usize) & (eff - 1), 0, "realloc align={align} eff={eff}");
            for i in 0..100usize {
                assert_eq!(unsafe { *p2.add(i) }, (i as u8).wrapping_mul(7));
            }
            unsafe { fast_ansi_free(0, p2) };
        }
    }

    #[test]
    fn fast_ansi_handles_cas_pointer_free_and_realloc() {
        let dir = std::env::temp_dir().join(format!("ark-malloc-cas-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = cas::CasStore::open_in(&dir).expect("open cas");
        // Publish base for is_cas_ptr check in this unit test process
        cas::arkfix_cas_base.store(store.base(), Ordering::Release);
        let data = b"hello ark cas realloc test payload!!";
        let cp = store.store(data).expect("store");
        assert!(cas::is_cas_ptr(cp as usize));
        // Free must be a safe no-op
        unsafe { fast_ansi_free(0, cp) };
        assert_eq!(unsafe { std::slice::from_raw_parts(cp, data.len()) }, data);
        // Realloc must copy out to fresh heap memory
        let hp = unsafe { fast_ansi_realloc(0, cp, data.len() + 32, 16) };
        assert!(!hp.is_null());
        assert!(!cas::is_cas_ptr(hp as usize));
        assert_eq!(unsafe { std::slice::from_raw_parts(hp, data.len()) }, data);
        unsafe { fast_ansi_free(0, hp) };
        let _ = std::fs::remove_dir_all(&dir);
    }
}
