// veh.rs — In-memory PE64 .pdata function resolver + zero-allocation VEH crash logger for ArkAscendedServer.exe.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use asa_abi::FnRange;

use crate::win32::{
    AddVectoredExceptionHandler, CloseHandle, CreateFileW, GetCurrentThreadId,
    RtlLookupFunctionEntry, RtlVirtualUnwind, SetFilePointer, WriteFile,
    EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, FILE_ATTRIBUTE_NORMAL, FILE_END,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_WRITE, INVALID_HANDLE_VALUE, OPEN_ALWAYS,
    RUNTIME_FUNCTION, UNW_FLAG_NHANDLER,
};

static EXE_BASE: AtomicUsize = AtomicUsize::new(0);
static EXE_SIZE: AtomicU32 = AtomicU32::new(0);
static PDATA_PTR: AtomicUsize = AtomicUsize::new(0);
static PDATA_LEN: AtomicUsize = AtomicUsize::new(0);
static VEH_ACTIVE: AtomicBool = AtomicBool::new(false);
static mut CRASH_LOG_W: [u16; 512] = [0u16; 512];

/// Read PE64 `.pdata` (DataDirectory[3]) table pointer and entry count from the loaded module image.
pub fn init_pdata_and_veh(exe_base: usize, exe_size: u32, crash_log_path: &std::path::Path) {
    EXE_BASE.store(exe_base, Ordering::Release);
    EXE_SIZE.store(exe_size, Ordering::Release);

    if exe_base != 0 {
        unsafe {
            let pe_off = *((exe_base + 0x3c) as *const u32) as usize;
            let opt = exe_base + pe_off + 24;
            let magic = *(opt as *const u16);
            if magic == 0x20B {
                // DataDirectory[3] = Exception Table (offset 112 + 3*8 = 136 from OptionalHeader)
                let pdata_rva = *((opt + 136) as *const u32) as usize;
                let pdata_sz = *((opt + 140) as *const u32) as usize;
                if pdata_rva != 0 && pdata_sz >= 12 {
                    PDATA_PTR.store(exe_base + pdata_rva, Ordering::Release);
                    PDATA_LEN.store(pdata_sz / 12, Ordering::Release);
                }
            }
        }
    }

    let wide: Vec<u16> = crash_log_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    if wide.len() <= 512 {
        unsafe {
            let dst = std::ptr::addr_of_mut!(CRASH_LOG_W) as *mut u16;
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        }
    }

    unsafe {
        AddVectoredExceptionHandler(1, Some(veh_handler));
    }
}

/// Binary-search `.pdata` RUNTIME_FUNCTION slice for an RVA (zero allocations, signal/VEH safe).
pub fn resolve_rva_in_slice(entries: &[RUNTIME_FUNCTION], rva: u32) -> FnRange {
    let idx = entries.partition_point(|f| f.BeginAddress <= rva);
    if idx == 0 {
        return FnRange::default();
    }
    let f = &entries[idx - 1];
    if rva < f.EndAddress {
        FnRange {
            begin_rva: f.BeginAddress,
            end_rva: f.EndAddress,
        }
    } else {
        FnRange::default()
    }
}

/// Binary-search the loaded executable's `.pdata` table for an RVA.
pub fn resolve_rva_fn(rva: u32) -> FnRange {
    let ptr = PDATA_PTR.load(Ordering::Acquire) as *const RUNTIME_FUNCTION;
    let len = PDATA_LEN.load(Ordering::Acquire);
    if ptr.is_null() || len == 0 {
        return FnRange::default();
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    resolve_rva_in_slice(slice, rva)
}

fn is_fatal_exception(code: u32) -> bool {
    matches!(
        code,
        0xC000_0005 // ACCESS_VIOLATION
        | 0xC000_0006 // IN_PAGE_ERROR
        | 0xC000_001D // ILLEGAL_INSTRUCTION
        | 0xC000_0094 // INT_DIVIDE_BY_ZERO
        | 0xC000_0096 // PRIV_INSTRUCTION
        | 0xC000_00FD // STACK_OVERFLOW
        | 0xC000_0409 // STACK_BUFFER_OVERRUN / FAST_FAIL
        | 0x8000_0002 // DATATYPE_MISALIGNMENT
    )
}

struct StackBuf {
    buf: [u8; 4096],
    len: usize,
}

impl StackBuf {
    fn new() -> Self {
        Self {
            buf: [0u8; 4096],
            len: 0,
        }
    }
    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl std::fmt::Write for StackBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let avail = self.buf.len().saturating_sub(self.len);
        let n = bytes.len().min(avail);
        self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
        self.len += n;
        Ok(())
    }
}

fn fmt_addr(out: &mut StackBuf, addr: u64) {
    let base = EXE_BASE.load(Ordering::Acquire) as u64;
    let sz = EXE_SIZE.load(Ordering::Acquire) as u64;
    if base != 0 && addr >= base && addr < base + sz {
        let rva = (addr - base) as u32;
        let fr = resolve_rva_fn(rva);
        if fr.begin_rva != 0 {
            let _ = write!(
                out,
                "ArkAscendedServer.exe+0x{rva:08X} [fn 0x{:08X}..0x{:08X} +0x{:X}]",
                fr.begin_rva,
                fr.end_rva,
                rva - fr.begin_rva
            );
        } else {
            let _ = write!(out, "ArkAscendedServer.exe+0x{rva:08X}");
        }
    } else {
        let _ = write!(out, "0x{addr:016X}");
    }
}

unsafe extern "system" fn veh_handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    if info.is_null() {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let rec = unsafe { &*(*info).ExceptionRecord };
    if !is_fatal_exception(rec.ExceptionCode) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    if VEH_ACTIVE.swap(true, Ordering::AcqRel) {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    let mut out = StackBuf::new();
    let tid = unsafe { GetCurrentThreadId() };
    let _ = writeln!(
        out,
        "\n=== ASA VEH FATAL EXCEPTION code=0x{:08X} tid={tid} ===",
        rec.ExceptionCode
    );
    let _ = write!(out, "Faulting IP: ");
    fmt_addr(&mut out, rec.ExceptionAddress as u64);
    let _ = writeln!(out);
    if rec.ExceptionCode == 0xC000_0005 && rec.NumberParameters >= 2 {
        let rw = match rec.ExceptionInformation[0] {
            0 => "READ",
            1 => "WRITE",
            8 => "EXEC",
            _ => "?",
        };
        let _ = writeln!(
            out,
            "AccessViolation: {rw} at 0x{:016X}",
            rec.ExceptionInformation[1]
        );
    }

    if !unsafe { (*info).ContextRecord }.is_null() {
        let mut ctx = unsafe { *(*info).ContextRecord };
        let _ = writeln!(
            out,
            "RAX=0x{:016X} RBX=0x{:016X} RCX=0x{:016X} RDX=0x{:016X}",
            ctx.Rax, ctx.Rbx, ctx.Rcx, ctx.Rdx
        );
        let _ = writeln!(
            out,
            "RSI=0x{:016X} RDI=0x{:016X} RSP=0x{:016X} RBP=0x{:016X}",
            ctx.Rsi, ctx.Rdi, ctx.Rsp, ctx.Rbp
        );
        let _ = writeln!(
            out,
            "R8 =0x{:016X} R9 =0x{:016X} R10=0x{:016X} R11=0x{:016X}",
            ctx.R8, ctx.R9, ctx.R10, ctx.R11
        );
        let _ = writeln!(out, "Stack trace (.pdata RtlVirtualUnwind):");
        for depth in 0..24 {
            let rip = ctx.Rip;
            if rip == 0 {
                break;
            }
            let _ = write!(out, "  #{depth:02} ");
            fmt_addr(&mut out, rip);
            let _ = writeln!(out);

            let mut img_base: u64 = 0;
            let rf = unsafe { RtlLookupFunctionEntry(rip, &mut img_base, std::ptr::null_mut()) };
            if rf.is_null() {
                // Leaf function fallback: pop return address from [RSP]
                if ctx.Rsp == 0 || (ctx.Rsp & 7) != 0 {
                    break;
                }
                let next_rip = unsafe { *(ctx.Rsp as *const u64) };
                if next_rip == 0 || next_rip == rip {
                    break;
                }
                ctx.Rip = next_rip;
                ctx.Rsp = ctx.Rsp.wrapping_add(8);
            } else {
                let mut hdata = std::ptr::null_mut();
                let mut est: u64 = 0;
                unsafe {
                    RtlVirtualUnwind(
                        UNW_FLAG_NHANDLER,
                        img_base,
                        rip,
                        rf,
                        &mut ctx,
                        &mut hdata,
                        &mut est,
                        std::ptr::null_mut(),
                    );
                }
            }
        }
    }

    let path_ptr = std::ptr::addr_of!(CRASH_LOG_W) as *const u16;
    if unsafe { *path_ptr } != 0 {
        let h = unsafe {
            CreateFileW(
                path_ptr,
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if !h.is_null() && h != INVALID_HANDLE_VALUE {
            unsafe {
                SetFilePointer(h, 0, std::ptr::null_mut(), FILE_END);
                let mut written = 0u32;
                let bytes = out.as_bytes();
                WriteFile(
                    h,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut written,
                    std::ptr::null_mut(),
                );
                CloseHandle(h);
            }
        }
    }

    VEH_ACTIVE.store(false, Ordering::Release);
    EXCEPTION_CONTINUE_SEARCH
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_searches_pdata_entries() {
        let entries = [
            RUNTIME_FUNCTION {
                BeginAddress: 0x1000,
                EndAddress: 0x1040,
                UnwindData: 0,
            },
            RUNTIME_FUNCTION {
                BeginAddress: 0x2000,
                EndAddress: 0x2500,
                UnwindData: 0,
            },
        ];
        assert_eq!(resolve_rva_in_slice(&entries, 0x0FFF), FnRange::default());
        assert_eq!(
            resolve_rva_in_slice(&entries, 0x1000),
            FnRange {
                begin_rva: 0x1000,
                end_rva: 0x1040
            }
        );
        assert_eq!(
            resolve_rva_in_slice(&entries, 0x103F),
            FnRange {
                begin_rva: 0x1000,
                end_rva: 0x1040
            }
        );
        assert_eq!(resolve_rva_in_slice(&entries, 0x1040), FnRange::default());
        assert_eq!(
            resolve_rva_in_slice(&entries, 0x2200),
            FnRange {
                begin_rva: 0x2000,
                end_rva: 0x2500
            }
        );
    }

    #[test]
    fn filters_fatal_vs_benign_exceptions() {
        assert!(is_fatal_exception(0xC000_0005));
        assert!(is_fatal_exception(0xC000_001D));
        assert!(!is_fatal_exception(0xE06D_7363)); // C++ EH
        assert!(!is_fatal_exception(0x406D_1388)); // SetThreadName
        assert!(!is_fatal_exception(0x8000_0003)); // Breakpoint
    }
}
