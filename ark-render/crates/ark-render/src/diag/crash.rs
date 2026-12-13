//! First-chance report for a fault inside this payload's own code, in every mode (the
//! bench exit probe only covers bench runs). It writes `crash-breadcrumb.txt` (the
//! installer's game watch shows its first line) and a `payload_exception` diag event,
//! naming the access, the payload RVA, its version and the call chain, so
//! `pdbscan <ark_payload.pdb> sym <rva>` names the function. Dec 13 2026: a Bronto mount
//! crashed in the payload and left neither file. The handler is removed on deactivate,
//! before the loader can `FreeLibrary` this module.
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering::{AcqRel, Acquire, Release}};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, RemoveVectoredExceptionHandler,
};

pub const BREADCRUMB: &str = "crash-breadcrumb.txt";

static HANDLER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REPORTED: AtomicBool = AtomicBool::new(false);
static RANGE: AtomicUsize = AtomicUsize::new(0);
static RANGE_END: AtomicUsize = AtomicUsize::new(0);

/// This payload module's `[base, end)`.
pub(super) fn own_range() -> (usize, usize) {
    let base = RANGE.load(Acquire);
    if base != 0 {
        return (base, RANGE_END.load(Acquire));
    }
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, GetModuleHandleExW,
    };
    let mut hmod = std::ptr::null_mut();
    let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
    let here = std::ptr::without_provenance::<u16>(game_toolkit::call::fn_addr(own_range as fn() -> (usize, usize)));
    if unsafe { GetModuleHandleExW(flags, here, &mut hmod) } == 0 {
        return (0, 0);
    }
    let base = hmod as usize;
    let end = base + unsafe { crate::ue::pe_image_size(base) };
    RANGE_END.store(end, Release);
    RANGE.store(base, Release);
    (base, end)
}

/// One line a player and an agent can both act on, e.g. `ark_payload v1014 crashed:
/// access violation reading 0x100000011 at ark_payload+0x17e867`.
pub(super) fn describe(code: u32, info: &[usize], rva: usize, version: u64) -> String {
    let what = match (code, info) {
        (0xC000_0005, [op, addr, ..]) => {
            let op = match op {
                0 => "reading",
                1 => "writing",
                8 => "executing",
                _ => "accessing",
            };
            format!("access violation {op} {addr:#x}")
        }
        (0xC000_0094, _) => "integer divide by zero".to_string(),
        (0xC000_001D, _) => "illegal instruction".to_string(),
        (0xC000_0409, _) => "stack buffer overrun / fail-fast".to_string(),
        _ => format!("exception {code:#x}"),
    };
    format!("ark_payload v{version} crashed: {what} at ark_payload+{rva:#x}")
}

unsafe extern "system" fn on_exception(info: *mut EXCEPTION_POINTERS) -> i32 {
    if !info.is_null() {
        let (rec, ctx) = unsafe { (&*(*info).ExceptionRecord, &*(*info).ContextRecord) };
        if is_own_fault(rec) && !REPORTED.swap(true, AcqRel) {
            report(rec, ctx, &crate::exe_dir());
        }
    }
    0 // EXCEPTION_CONTINUE_SEARCH: the game's own crash handling still runs.
}

/// A hardware fault whose instruction is in this payload: not C++ throws (0xE06D7363),
/// and not a stack overflow (the handler would run on the overflowed stack).
fn is_own_fault(rec: &windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD) -> bool {
    let code = rec.ExceptionCode as u32;
    if code < 0xC000_0000 || code == 0xE06D_7363 || code == 0xC000_00FD {
        return false;
    }
    let (base, end) = own_range();
    base != 0 && (base..end).contains(&(rec.ExceptionAddress as usize))
}

fn report(
    rec: &windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD,
    ctx: &windows_sys::Win32::System::Diagnostics::Debug::CONTEXT,
    dir: &std::path::Path,
) {
    let (base, _) = own_range();
    let rip = rec.ExceptionAddress as usize;
    let n = (rec.NumberParameters as usize).min(rec.ExceptionInformation.len());
    let params: Vec<usize> = rec.ExceptionInformation[..n].to_vec();
    let line = describe(rec.ExceptionCode as u32, &params, rip - base, crate::host::payload_version());
    let stack = super::failures::stack_of(ctx);
    let text = format!(
        "{line}\nstack: {stack}\npayload tag {}; name it with: pdbscan <ark_payload.pdb of this build> sym {:#x}\n",
        crate::PAYLOAD_TAG,
        rip - base
    );
    let _ = std::fs::write(dir.join(BREADCRUMB), &text);
    crate::log(&format!("diag: {line} (stack: {stack})"));
    super::event("payload_exception", &line, &format!("\"rva\":{},\"stack\":\"{}\"", rip - base, super::json_escape(&stack)));
}

/// Registers the handler (once per payload generation).
pub(super) fn install() {
    own_range();
    if !HANDLER.load(Acquire).is_null() {
        return;
    }
    let h = unsafe { AddVectoredExceptionHandler(1, Some(on_exception)) };
    HANDLER.store(h, Release);
}

/// Removes the handler: the loader may unload this module after deactivate.
pub(super) fn remove() {
    let h = HANDLER.swap(std::ptr::null_mut(), AcqRel);
    if !h.is_null() {
        unsafe { RemoveVectoredExceptionHandler(h) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_bronto_fault_like_a_player_and_pdbscan_need_it() {
        assert_eq!(
            describe(0xC000_0005, &[0, 0x1_0000_0011], 0x17e867, 1014),
            "ark_payload v1014 crashed: access violation reading 0x100000011 at ark_payload+0x17e867"
        );
        assert!(describe(0xC000_0005, &[8, 0x10], 1, 1).contains("executing 0x10"));
        assert!(describe(0xC000_0094, &[], 1, 1).contains("divide by zero"));
        assert!(describe(0xC000_0096, &[], 1, 1).contains("exception 0xc0000096"));
    }

    #[test]
    fn a_fault_in_payload_code_writes_the_breadcrumb_and_others_do_not_count() {
        use windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_RECORD;
        use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, RtlCaptureContext};
        let (base, _) = own_range();
        let mut rec: EXCEPTION_RECORD = unsafe { std::mem::zeroed() };
        rec.ExceptionCode = 0xC000_0005u32 as i32;
        rec.ExceptionAddress = std::ptr::without_provenance_mut(base + 0x1000);
        rec.NumberParameters = 2;
        rec.ExceptionInformation[1] = 0x1_0000_0011;
        assert!(is_own_fault(&rec));

        #[repr(C, align(16))]
        struct Aligned(CONTEXT);
        let mut ctx = Aligned(unsafe { std::mem::zeroed() });
        unsafe { RtlCaptureContext(&mut ctx.0) };
        let dir = std::env::temp_dir().join(format!("openark-crash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        report(&rec, &ctx.0, &dir);
        let text = std::fs::read_to_string(dir.join(BREADCRUMB)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let first = text.lines().next().unwrap();
        assert!(first.ends_with("crashed: access violation reading 0x100000011 at ark_payload+0x1000"), "{first}");
        assert!(text.contains("\nstack: ") && text.contains("sym 0x1000"), "{text}");

        let mut other = rec;
        other.ExceptionAddress = std::ptr::without_provenance_mut(0x10);
        assert!(!is_own_fault(&other), "a fault outside the payload is the game's");
        other = rec;
        other.ExceptionCode = 0xE06D_7363u32 as i32;
        assert!(!is_own_fault(&other), "a C++ throw is not a crash");
        other.ExceptionCode = 0xC000_00FDu32 as i32;
        assert!(!is_own_fault(&other), "stack overflow is left alone");
    }

    #[test]
    fn own_range_contains_this_code() {
        let (base, end) = own_range();
        let here = game_toolkit::call::fn_addr(own_range as fn() -> (usize, usize));
        assert!(base != 0 && base <= here && here < end, "{base:#x}..{end:#x} vs {here:#x}");
    }
}
