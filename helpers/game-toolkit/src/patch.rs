//! In-place code/data patching behind an RAII page-protection guard.
//!
//! [`patch_bytes`] returns the original bytes so callers can restore
//! them exactly. Windows uses `VirtualProtect` plus
//! `FlushInstructionCache`; Linux uses page-rounded `mprotect`. Every
//! failure is a typed [`PatchError`] — nothing here panics or silently
//! continues with the wrong protection.

use crate::ptr::{DefaultUserAddr, Validity};
use std::fmt;

/// Why a patch operation failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchError {
    /// Address failed validity or was null.
    InvalidAddress {
        /// The offending address.
        addr: usize,
    },
    /// Address arithmetic overflowed.
    Overflow {
        /// Base address of the attempted operation.
        addr: usize,
    },
    /// An empty byte slice was supplied.
    EmptyPatch,
    /// Changing page protection failed (OS error code when available).
    ProtectFailed {
        /// Address whose protection could not change.
        addr: usize,
        /// OS error code, or `-1` when the platform reports none.
        code: i32,
    },
    /// Restoring the previous protection failed.
    RestoreFailed {
        /// Address whose protection could not be restored.
        addr: usize,
        /// OS error code, or `-1` when the platform reports none.
        code: i32,
    },
    /// This platform has no protection-change implementation.
    UnsupportedPlatform,
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAddress { addr } => write!(f, "invalid patch address {addr:#x}"),
            Self::Overflow { addr } => write!(f, "patch address overflow at {addr:#x}"),
            Self::EmptyPatch => write!(f, "empty patch"),
            Self::ProtectFailed { addr, code } => {
                write!(f, "protect failed at {addr:#x} (os error {code})")
            }
            Self::RestoreFailed { addr, code } => {
                write!(f, "restore protection failed at {addr:#x} (os error {code})")
            }
            Self::UnsupportedPlatform => write!(f, "unsupported platform for patching"),
        }
    }
}

impl std::error::Error for PatchError {}

/// Raw protection value: a Windows `PAGE_*` constant on Windows, a
/// `PROT_*` bitmask on Unix, `0` elsewhere.
#[cfg(windows)]
const PROT_RWX: u32 = 0x40; // PAGE_EXECUTE_READWRITE
#[cfg(unix)]
const PROT_RWX: u32 = (libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) as u32;
#[cfg(not(any(windows, unix)))]
const PROT_RWX: u32 = 0;

/// Current `PROT_*` mask for the page containing `addr`, read from
/// `/proc/self/maps`; defaults to read+write when unknown.
#[cfg(unix)]
fn current_prot(addr: usize) -> u32 {
    let mut prot = (libc::PROT_READ | libc::PROT_WRITE) as u32;
    if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
        for line in maps.lines() {
            let mut fields = line.split_whitespace();
            let (Some(range), Some(perms)) = (fields.next(), fields.next()) else {
                continue;
            };
            let Some((start, end)) = range.split_once('-') else {
                continue;
            };
            let (Ok(start), Ok(end)) = (usize::from_str_radix(start, 16), usize::from_str_radix(end, 16)) else {
                continue;
            };
            if (start..end).contains(&addr) {
                prot = 0;
                let chars: Vec<char> = perms.chars().collect();
                if chars.first() == Some(&'r') {
                    prot |= libc::PROT_READ as u32;
                }
                if chars.get(1) == Some(&'w') {
                    prot |= libc::PROT_WRITE as u32;
                }
                if chars.get(2) == Some(&'x') {
                    prot |= libc::PROT_EXEC as u32;
                }
                break;
            }
        }
    }
    prot
}

/// Asks the OS to set protection on `[addr, addr + len)`.
///
/// Returns the previous protection value: the first page's `PAGE_*`
/// protection on Windows, and the `/proc/self/maps` mask of the first
/// page on Unix.
#[cfg(any(windows, unix))]
fn platform_protect(addr: usize, len: usize, prot: u32) -> Result<u32, i32> {
    #[cfg(windows)]
    {
        use std::os::raw::c_void;
        unsafe extern "system" {
            fn VirtualProtect(
                lp_address: *mut c_void,
                dw_size: usize,
                fl_new_protect: u32,
                lpfl_old_protect: *mut u32,
            ) -> i32;
            fn FlushInstructionCache(process: isize, lp_base: *const c_void, dw_size: usize) -> i32;
        }
        let mut old: u32 = 0;
        // SAFETY: caller guarantees `[addr, addr+len)` is committed
        // memory in this process.
        let ok = unsafe { VirtualProtect(addr as *mut c_void, len, prot, std::ptr::addr_of_mut!(old)) };
        if ok == 0 {
            // SAFETY: process handle -1 is the current process.
            let code = unsafe { GetLastError() };
            return Err(code as i32);
        }
        // Flush so patched code is observed by the instruction cache.
        // SAFETY: -1 = current process; range is committed memory.
        let _ = unsafe { FlushInstructionCache(-1, addr as *const c_void, len) };
        Ok(old)
    }
    #[cfg(unix)]
    {
        let page = page_size();
        let start = addr & !(page - 1);
        let end = addr
            .checked_add(len)
            .ok_or(-1_i32)?
            .checked_add(page - 1)
            .ok_or(-1_i32)?
            & !(page - 1);
        let rounded_len = end - start;
        // `mprotect` cannot report the previous mask, so read it from
        // `/proc/self/maps` before changing anything; restoring a
        // synthesized RWX would leak executable heap pages.
        let previous = current_prot(start);
        // SAFETY: caller guarantees the range is committed memory.
        let rc = unsafe { libc::mprotect(start as *mut std::ffi::c_void, rounded_len, prot as i32) };
        if rc != 0 {
            let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            Err(code)
        } else {
            Ok(previous)
        }
    }
}

#[cfg(unix)]
fn page_size() -> usize {
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size > 0 { size as usize } else { 4096 }
}

#[cfg(windows)]
unsafe extern "system" {
    fn GetLastError() -> u32;
}

#[cfg(not(any(windows, unix)))]
fn platform_protect(_addr: usize, _len: usize, _prot: u32) -> Result<u32, i32> {
    Err(-1)
}

/// RAII guard that makes `[addr, addr + len)` writable+executable and
/// restores the previous protection on drop (flushing the instruction
/// cache first on Windows). Restore failures in `drop` are ignored by
/// necessity — callers needing fallible restore should keep the handle
/// and use [`ProtectGuard::restore`].
pub struct ProtectGuard {
    addr: usize,
    len: usize,
    saved: u32,
    active: bool,
}

impl ProtectGuard {
    /// Makes the range RWX, remembering its previous protection.
    ///
    /// # Safety
    /// `[addr, addr + len)` must be committed memory owned by this
    /// process and must not be executed by other threads while patched.
    pub unsafe fn new(addr: usize, len: usize) -> Result<Self, PatchError> {
        if !DefaultUserAddr::is_valid(addr) {
            return Err(PatchError::InvalidAddress { addr });
        }
        if len == 0 {
            return Err(PatchError::EmptyPatch);
        }
        addr.checked_add(len).ok_or(PatchError::Overflow { addr })?;
        // SAFETY: forwarded from this function's safety contract.
        let saved = platform_protect(addr, len, PROT_RWX).map_err(|code| {
            if cfg!(not(any(windows, unix))) {
                PatchError::UnsupportedPlatform
            } else {
                PatchError::ProtectFailed { addr, code }
            }
        })?;
        Ok(Self {
            addr,
            len,
            saved,
            active: true,
        })
    }

    /// Restores the saved protection now. Idempotent.
    pub fn restore(&mut self) -> Result<(), PatchError> {
        if !self.active {
            return Ok(());
        }
        self.active = false;
        platform_protect(self.addr, self.len, self.saved)
            .map_err(|code| PatchError::RestoreFailed { addr: self.addr, code })?;
        Ok(())
    }

    /// The range this guard covers.
    #[inline]
    pub fn range(&self) -> (usize, usize) {
        (self.addr, self.len)
    }
}

impl Drop for ProtectGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

impl fmt::Debug for ProtectGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProtectGuard")
            .field("addr", &self.addr)
            .field("len", &self.len)
            .field("active", &self.active)
            .finish()
    }
}

/// Overwrites `bytes.len()` bytes at `addr`, returning the original
/// bytes so the caller can restore them with a second call.
///
/// # Safety
/// `addr` must point to committed, writable-after-protect memory, and
/// no other thread may execute or race the patched range concurrently.
pub unsafe fn patch_bytes(addr: usize, bytes: &[u8]) -> Result<Vec<u8>, PatchError> {
    if bytes.is_empty() {
        return Err(PatchError::EmptyPatch);
    }
    if !DefaultUserAddr::is_valid(addr) {
        return Err(PatchError::InvalidAddress { addr });
    }
    let end = addr.checked_add(bytes.len()).ok_or(PatchError::Overflow { addr })?;
    if !DefaultUserAddr::is_valid(end.saturating_sub(1)) {
        return Err(PatchError::InvalidAddress { addr: end });
    }
    // SAFETY: forwarded; validity and range checked above.
    let mut guard = unsafe { ProtectGuard::new(addr, bytes.len()) }?;
    // SAFETY: range committed and now RWX per this function's contract.
    let saved = unsafe { std::slice::from_raw_parts(addr as *const u8, bytes.len()) }.to_vec();
    // SAFETY: same range, length matched.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
    }
    guard.restore()?;
    Ok(saved)
}

/// Writes `new_val` into a pointer-sized slot, returning the previous
/// value. The slot's protection is restored afterwards.
///
/// # Safety
/// `slot` must point to a committed `usize` in this process.
pub unsafe fn patch_ptr_slot(slot: *mut usize, new_val: usize) -> Result<usize, PatchError> {
    if slot.is_null() || !DefaultUserAddr::is_valid(slot as usize) {
        return Err(PatchError::InvalidAddress { addr: slot as usize });
    }
    let addr = slot as usize;
    // SAFETY: forwarded contract.
    let mut guard = unsafe { ProtectGuard::new(addr, std::mem::size_of::<usize>()) }?;
    // SAFETY: slot valid and now RWX per contract.
    let old = unsafe { std::ptr::read_unaligned(slot) };
    // SAFETY: same slot, now RWX.
    unsafe { std::ptr::write_unaligned(slot, new_val) };
    guard.restore()?;
    Ok(old)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_bytes_round_trip_on_heap() {
        let buf: &'static mut [u8] = Box::leak(vec![0xAA_u8; 64].into_boxed_slice());
        let addr = buf.as_mut_ptr() as usize;
        let saved = unsafe { patch_bytes(addr, &[1, 2, 3, 4]) }.expect("patch ok");
        assert_eq!(saved, vec![0xAA, 0xAA, 0xAA, 0xAA]);
        assert_eq!(&buf[..4], &[1, 2, 3, 4]);
        assert_eq!(&buf[4..8], &[0xAA; 4]);
        let restored = unsafe { patch_bytes(addr, &saved) }.expect("restore ok");
        assert_eq!(restored, vec![1, 2, 3, 4]);
        assert_eq!(&buf[..4], &[0xAA; 4]);
    }

    #[test]
    fn patch_ptr_slot_swaps_value() {
        let slot: &'static mut usize = Box::leak(Box::new(11_usize));
        let old = unsafe { patch_ptr_slot(slot as *mut usize, 22) }.expect("slot patch ok");
        assert_eq!(old, 11);
        assert_eq!(*slot, 22);
    }

    #[test]
    fn patch_rejects_invalid_inputs() {
        assert_eq!(
            unsafe { patch_bytes(0, &[1]) },
            Err(PatchError::InvalidAddress { addr: 0 })
        );
        assert_eq!(unsafe { patch_bytes(0x1_0000, &[]) }, Err(PatchError::EmptyPatch));
        assert_eq!(
            unsafe { patch_ptr_slot(std::ptr::null_mut(), 1) },
            Err(PatchError::InvalidAddress { addr: 0 })
        );
        let err = unsafe { patch_bytes(0x1_0000, &[1]) };
        // Address is valid user space but uncommitted; must fail closed
        // with a typed error rather than crash or succeed silently.
        // (On some loaders 0x10000 may be committed; then it patched.)
        match err {
            Ok(_) | Err(PatchError::ProtectFailed { .. }) => {}
            Err(other) => panic!("unexpected error variant: {other:?}"),
        }
    }

    #[test]
    fn error_display_is_typed() {
        assert!(PatchError::EmptyPatch.to_string().contains("empty"));
        assert!(PatchError::InvalidAddress { addr: 0x10 }.to_string().contains("0x10"));
    }
}
