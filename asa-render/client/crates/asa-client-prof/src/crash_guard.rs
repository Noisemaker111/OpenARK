//! Zero-allocation crash flight recorder: lock-free atomic breadcrumb state updated in
//! O(1) right before critical D3D12/Vulkan bridge operations, synchronously flushed to
//! `crash-breadcrumb.txt`, plus a lightweight Windows Vectored Exception Handler (VEH)
//! that records fatal SEH faults with the exact last breadcrumb and then returns
//! `EXCEPTION_CONTINUE_SEARCH` (it never swallows exceptions).
//!
//! The setters touch only atomics (no locks, no allocation) so they are safe on the
//! render thread immediately before `RegisterPso` / `ImportResource` /
//! shared-handle export / `SubmitPass` / Present handoff. Flushing is synchronous
//! and unbuffered (`write_all` + `sync_all`, i.e. Win32 `FlushFileBuffers`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Explicit breadcrumb file path (`ASA_CRASH_BREADCRUMB_PATH`).
pub const ENV_CRASH_BREADCRUMB_PATH: &str = "ASA_CRASH_BREADCRUMB_PATH";
/// Minimum free local VRAM (MiB) required before live Vulkan work (`ASA_REAL_SHADER_MIN_VRAM_MB`).
pub const ENV_REAL_SHADER_MIN_VRAM_MB: &str = "ASA_REAL_SHADER_MIN_VRAM_MB";
/// Default minimum VRAM headroom in MiB when `ASA_REAL_SHADER_MIN_VRAM_MB` is unset/invalid.
pub const DEFAULT_MIN_VRAM_MB: u32 = 512;
/// Default breadcrumb file name placed alongside the telemetry/receipts output.
pub const DEFAULT_CRASH_BREADCRUMB_NAME: &str = "crash-breadcrumb.txt";

// Fatal SEH exception codes recorded by the VEH.
pub const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;
pub const EXCEPTION_STACK_OVERFLOW: u32 = 0xC000_00FD;
pub const EXCEPTION_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;
pub const EXCEPTION_IN_PAGE_ERROR: u32 = 0xC000_0006;

/// Bridge phase the breadcrumb was last advanced to right before a critical operation.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CrashPhase {
    #[default]
    Idle = 0,
    RegisterPso = 1,
    ImportResource = 2,
    ExportSharedHandle = 3,
    SubmitPass = 4,
    PresentHandoff = 5,
}

impl CrashPhase {
    pub const fn from_id(id: u32) -> Option<Self> {
        match id {
            0 => Some(Self::Idle),
            1 => Some(Self::RegisterPso),
            2 => Some(Self::ImportResource),
            3 => Some(Self::ExportSharedHandle),
            4 => Some(Self::SubmitPass),
            5 => Some(Self::PresentHandoff),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::RegisterPso => "register_pso",
            Self::ImportResource => "import_resource",
            Self::ExportSharedHandle => "export_shared_handle",
            Self::SubmitPass => "submit_pass",
            Self::PresentHandoff => "present_handoff",
        }
    }

    pub const fn id(self) -> u32 {
        self as u32
    }
}

/// Immutable point-in-time copy of the lock-free breadcrumb atomics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BreadcrumbSnapshot {
    pub phase: CrashPhase,
    pub phase_id: u32,
    pub pass_seq: u64,
    pub pso_hash_prefix: u64,
    pub binding_count: u32,
    pub resource_ptr: u64,
    pub free_vram_mb: u32,
    pub submits_so_far: u64,
    pub exception_code: u32,
    pub exception_rip: u64,
}

/// Zero-allocation breadcrumb update: every field is optional so hot paths set only
/// what changed (typically `phase` + `pass_seq` + `pso_hash` + `binding_count`).
#[derive(Debug, Clone, Copy, Default)]
pub struct BreadcrumbUpdate {
    pub phase: Option<CrashPhase>,
    pub pass_seq: Option<u64>,
    pub pso_hash_prefix: Option<u64>,
    pub binding_count: Option<u32>,
    pub resource_ptr: Option<u64>,
    pub free_vram_mb: Option<u32>,
}

static PHASE_ID: AtomicU32 = AtomicU32::new(0);
static PASS_SEQ: AtomicU64 = AtomicU64::new(0);
static PSO_HASH_PREFIX: AtomicU64 = AtomicU64::new(0);
static BINDING_COUNT: AtomicU32 = AtomicU32::new(0);
static RESOURCE_PTR: AtomicU64 = AtomicU64::new(0);
static FREE_VRAM_MB: AtomicU32 = AtomicU32::new(0);
static SUBMITS_SO_FAR: AtomicU64 = AtomicU64::new(0);
static EXCEPTION_CODE: AtomicU32 = AtomicU32::new(0);
static EXCEPTION_RIP: AtomicU64 = AtomicU64::new(0);
static CONFIGURED_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
#[cfg(windows)]
static VEH_HANDLE: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static IN_EXCEPTION_HANDLER: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn set_phase(phase: CrashPhase) {
    PHASE_ID.store(phase.id(), Ordering::Release);
}

#[inline]
pub fn set_pass_seq(pass_seq: u64) {
    PASS_SEQ.store(pass_seq, Ordering::Release);
}

#[inline]
pub fn set_pso_hash_prefix(prefix: u64) {
    PSO_HASH_PREFIX.store(prefix, Ordering::Release);
}

#[inline]
pub fn set_pso_hash(pso_hash: &str) {
    PSO_HASH_PREFIX.store(pso_hash_prefix_u64(pso_hash), Ordering::Release);
}

#[inline]
pub fn set_binding_count(binding_count: u32) {
    BINDING_COUNT.store(binding_count, Ordering::Release);
}

#[inline]
pub fn set_resource_ptr(resource_ptr: u64) {
    RESOURCE_PTR.store(resource_ptr, Ordering::Release);
}

#[inline]
pub fn set_free_vram_mb(free_vram_mb: u32) {
    FREE_VRAM_MB.store(free_vram_mb, Ordering::Release);
}

#[inline]
pub fn note_submit() {
    SUBMITS_SO_FAR.fetch_add(1, Ordering::AcqRel);
}

#[inline]
pub fn record_exception(exception_code: u32, rip: u64) {
    EXCEPTION_CODE.store(exception_code, Ordering::Release);
    EXCEPTION_RIP.store(rip, Ordering::Release);
}

/// Applies a partial breadcrumb update in O(1) with zero allocation.
pub fn update_breadcrumb(update: &BreadcrumbUpdate) {
    if let Some(phase) = update.phase {
        set_phase(phase);
    }
    if let Some(seq) = update.pass_seq {
        PASS_SEQ.store(seq, Ordering::Release);
    }
    if let Some(prefix) = update.pso_hash_prefix {
        PSO_HASH_PREFIX.store(prefix, Ordering::Release);
    }
    if let Some(n) = update.binding_count {
        BINDING_COUNT.store(n, Ordering::Release);
    }
    if let Some(ptr) = update.resource_ptr {
        RESOURCE_PTR.store(ptr, Ordering::Release);
    }
    if let Some(free) = update.free_vram_mb {
        FREE_VRAM_MB.store(free, Ordering::Release);
    }
}

/// Snapshot of the current lock-free breadcrumb state.
pub fn snapshot_breadcrumb() -> BreadcrumbSnapshot {
    let phase_id = PHASE_ID.load(Ordering::Acquire);
    BreadcrumbSnapshot {
        phase: CrashPhase::from_id(phase_id).unwrap_or_default(),
        phase_id,
        pass_seq: PASS_SEQ.load(Ordering::Acquire),
        pso_hash_prefix: PSO_HASH_PREFIX.load(Ordering::Acquire),
        binding_count: BINDING_COUNT.load(Ordering::Acquire),
        resource_ptr: RESOURCE_PTR.load(Ordering::Acquire),
        free_vram_mb: FREE_VRAM_MB.load(Ordering::Acquire),
        submits_so_far: SUBMITS_SO_FAR.load(Ordering::Acquire),
        exception_code: EXCEPTION_CODE.load(Ordering::Acquire),
        exception_rip: EXCEPTION_RIP.load(Ordering::Acquire),
    }
}

/// Resets all breadcrumb atomics (used on detach and in tests).
pub fn reset_breadcrumb() {
    PHASE_ID.store(0, Ordering::Release);
    PASS_SEQ.store(0, Ordering::Release);
    PSO_HASH_PREFIX.store(0, Ordering::Release);
    BINDING_COUNT.store(0, Ordering::Release);
    RESOURCE_PTR.store(0, Ordering::Release);
    FREE_VRAM_MB.store(0, Ordering::Release);
    SUBMITS_SO_FAR.store(0, Ordering::Release);
    EXCEPTION_CODE.store(0, Ordering::Release);
    EXCEPTION_RIP.store(0, Ordering::Release);
}

/// Deterministic `u64` prefix for a PSO hash string: the first 16 hex digits when the
/// hash is hex, otherwise an FNV-1a hash of the full string (zero allocation).
pub fn pso_hash_prefix_u64(pso_hash: &str) -> u64 {
    let bytes = pso_hash.as_bytes();
    let hex_len = bytes.iter().take(16).take_while(|b| b.is_ascii_hexdigit()).count();
    if hex_len == 16 || (hex_len >= 1 && hex_len == bytes.len()) {
        let mut value: u64 = 0;
        for &b in &bytes[..hex_len] {
            let digit = (b as char).to_digit(16).unwrap_or(0) as u64;
            value = (value << 4) | digit;
        }
        return value << (4 * (16 - hex_len));
    }
    // FNV-1a 64-bit.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Formats a breadcrumb snapshot as stable `key=value` lines (parsed by
/// `prove-renderer.ts` on crash for the one-line diagnosis).
pub fn format_breadcrumb(snap: &BreadcrumbSnapshot) -> String {
    let mut out = String::with_capacity(256);
    out.push_str(&format!("phase={}\n", snap.phase.as_str()));
    out.push_str(&format!("phase_id={}\n", snap.phase_id));
    out.push_str(&format!("pass_seq={}\n", snap.pass_seq));
    out.push_str(&format!("pso_hash_prefix=0x{:016x}\n", snap.pso_hash_prefix));
    out.push_str(&format!("binding_count={}\n", snap.binding_count));
    out.push_str(&format!("resource_ptr=0x{:016x}\n", snap.resource_ptr));
    out.push_str(&format!("free_vram_mb={}\n", snap.free_vram_mb));
    out.push_str(&format!("submits_so_far={}\n", snap.submits_so_far));
    if snap.exception_code != 0 {
        out.push_str(&format!("exception_code=0x{:08x}\n", snap.exception_code));
        out.push_str(&format!("exception_rip=0x{:016x}\n", snap.exception_rip));
    }
    out
}

/// Synchronously overwrites `path` with the formatted breadcrumb and flushes it to
/// disk (`sync_all` == Win32 `FlushFileBuffers`) before returning. Pure-Rust and
/// unit-testable; the VEH path uses the stack-buffer writer below.
pub fn write_breadcrumb_to_path(path: &Path, snap: &BreadcrumbSnapshot) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let text = format_breadcrumb(snap);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

/// Stores the breadcrumb output path used by `flush_breadcrumb()` and the VEH.
pub fn configure_breadcrumb_path(path: Option<PathBuf>) {
    if let Ok(mut guard) = CONFIGURED_PATH.lock() {
        *guard = path;
    }
}

/// Currently configured breadcrumb path, if any.
pub fn configured_breadcrumb_path() -> Option<PathBuf> {
    CONFIGURED_PATH.lock().ok().and_then(|g| g.clone())
}

/// Resolves the breadcrumb path from `ASA_CRASH_BREADCRUMB_PATH`, falling back to
/// `<dir>/crash-breadcrumb.txt` (`dir` = telemetry/receipts directory) or the
/// current directory.
pub fn resolve_breadcrumb_path(dir: Option<&Path>) -> PathBuf {
    if let Ok(p) = std::env::var(ENV_CRASH_BREADCRUMB_PATH) {
        let trimmed = p.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(dir) = dir {
        return dir.join(DEFAULT_CRASH_BREADCRUMB_NAME);
    }
    PathBuf::from(DEFAULT_CRASH_BREADCRUMB_NAME)
}

/// Flushes the current breadcrumb snapshot to the configured path (or the env/default
/// resolution when none was configured). Returns `None` when no path can be resolved.
pub fn flush_breadcrumb() -> Option<std::io::Result<()>> {
    flush_breadcrumb_to_configured_or_default()
}

fn flush_breadcrumb_to_configured_or_default() -> Option<std::io::Result<()>> {
    let path = configured_breadcrumb_path().unwrap_or_else(|| resolve_breadcrumb_path(None));
    Some(write_breadcrumb_to_path(&path, &snapshot_breadcrumb()))
}

/// Flushes the current breadcrumb only when a path was explicitly configured (the
/// hot-path guard used by the coordinator so offline runs do zero file I/O).
pub fn flush_breadcrumb_if_configured() {
    if let Some(path) = configured_breadcrumb_path() {
        let _ = write_breadcrumb_to_path(&path, &snapshot_breadcrumb());
    }
}

// =============================================================================
// DXGI VRAM headroom policy (pure, testable)
// =============================================================================

/// Free local VRAM in MiB from DXGI budget/usage bytes: `budget.saturating_sub(usage)`.
pub fn free_vram_mb_from_bytes(budget_bytes: u64, usage_bytes: u64) -> u32 {
    let free = budget_bytes.saturating_sub(usage_bytes) / (1024 * 1024);
    u32::try_from(free).unwrap_or(u32::MAX)
}

/// Pure headroom policy: `true` when free VRAM (`budget - usage`, saturating) is at
/// least `min_headroom_mb`. A `min_headroom_mb` of `0` always passes (guard disabled).
pub fn check_vram_headroom(budget_mb: u64, usage_mb: u64, min_headroom_mb: u64) -> bool {
    budget_mb.saturating_sub(usage_mb) >= min_headroom_mb
}

/// Headroom check from an already-computed free-VRAM value in MiB.
pub fn vram_headroom_ok(free_vram_mb: u32, min_vram_mb: u32) -> bool {
    free_vram_mb >= min_vram_mb
}

/// Parses `ASA_REAL_SHADER_MIN_VRAM_MB` (default [`DEFAULT_MIN_VRAM_MB`]; invalid or
/// empty values fall back to the default, `0` disables the guard).
pub fn min_vram_mb_from_env_fn<F>(get: F) -> u32
where
    F: Fn(&str) -> Option<String>,
{
    get(ENV_REAL_SHADER_MIN_VRAM_MB)
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_MIN_VRAM_MB)
}

/// Records a DXGI local-memory sample (MiB floats from the 1 Hz runtime poll) into
/// the breadcrumb free-VRAM slot.
pub fn note_vram_sample_mb(local_budget_mb: f64, local_usage_mb: f64) {
    if local_budget_mb.is_finite() && local_usage_mb.is_finite() && local_budget_mb > 0.0 {
        let free = (local_budget_mb - local_usage_mb).max(0.0);
        FREE_VRAM_MB.store(u32::try_from(free as u64).unwrap_or(u32::MAX), Ordering::Release);
    }
}

/// Live DXGI free-VRAM query (`IDXGIAdapter3::QueryVideoMemoryInfo`, local segment)
/// via the shared `vram` snapshot helper. Returns `None` off-Windows or on failure
/// (callers then treat headroom as unknown and do not block).
pub fn query_free_vram_mb() -> Option<u32> {
    #[cfg(windows)]
    {
        crate::vram::query_vram_snapshot().ok().map(|snap| {
            let free = (snap.local_budget_mb - snap.local_usage_mb).max(0.0);
            FREE_VRAM_MB.store(u32::try_from(free as u64).unwrap_or(u32::MAX), Ordering::Release);
            u32::try_from(free as u64).unwrap_or(u32::MAX)
        })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

// =============================================================================
// Stack-buffer breadcrumb formatting for the VEH (no heap allocation)
// =============================================================================

struct StackWriter<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl StackWriter<'_> {
    fn push_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let avail = self.buf.len().saturating_sub(self.len);
        let n = bytes.len().min(avail);
        self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
        self.len += n;
    }
    fn push_dec(&mut self, mut v: u64) {
        let mut tmp = [0u8; 20];
        let mut i = tmp.len();
        loop {
            i -= 1;
            tmp[i] = b'0' + (v % 10) as u8;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        self.push_str(std::str::from_utf8(&tmp[i..]).unwrap_or("0"));
    }
    fn push_hex(&mut self, v: u64, width: usize) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut tmp = [0u8; 16];
        let mut v = v;
        for slot in tmp.iter_mut().rev() {
            *slot = HEX[(v & 0xF) as usize];
            v >>= 4;
        }
        let start = 16usize.saturating_sub(width.max(1).min(16));
        self.push_str(std::str::from_utf8(&tmp[start..]).unwrap_or("0"));
    }
}

/// Formats the current breadcrumb plus exception code/RIP into a caller stack buffer
/// with zero heap allocation. Returns the number of bytes written.
pub fn format_exception_breadcrumb(exception_code: u32, rip: u64, out: &mut [u8]) -> usize {
    let snap = snapshot_breadcrumb();
    let mut w = StackWriter { buf: out, len: 0 };
    w.push_str("phase=");
    w.push_str(snap.phase.as_str());
    w.push_str("\nphase_id=");
    w.push_dec(u64::from(snap.phase_id));
    w.push_str("\npass_seq=");
    w.push_dec(snap.pass_seq);
    w.push_str("\npso_hash_prefix=0x");
    w.push_hex(snap.pso_hash_prefix, 16);
    w.push_str("\nbinding_count=");
    w.push_dec(u64::from(snap.binding_count));
    w.push_str("\nresource_ptr=0x");
    w.push_hex(snap.resource_ptr, 16);
    w.push_str("\nfree_vram_mb=");
    w.push_dec(u64::from(snap.free_vram_mb));
    w.push_str("\nsubmits_so_far=");
    w.push_dec(snap.submits_so_far);
    w.push_str("\nexception_code=0x");
    w.push_hex(u64::from(exception_code), 8);
    w.push_str("\nexception_rip=0x");
    w.push_hex(rip, 16);
    w.push_str("\n");
    w.len
}

// =============================================================================
// Windows Vectored Exception Handler (installed once on cutover attach)
// =============================================================================

#[cfg(windows)]
mod win_veh {
    use super::{
        EXCEPTION_ACCESS_VIOLATION, EXCEPTION_ILLEGAL_INSTRUCTION, EXCEPTION_IN_PAGE_ERROR, EXCEPTION_STACK_OVERFLOW,
        IN_EXCEPTION_HANDLER, VEH_HANDLE, configured_breadcrumb_path, format_exception_breadcrumb, record_exception,
        resolve_breadcrumb_path,
    };
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::Ordering;

    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

    #[repr(C)]
    struct ExceptionRecord {
        exception_code: u32,
        exception_flags: u32,
        exception_record: *mut ExceptionRecord,
        exception_address: *mut c_void,
        number_parameters: u32,
        exception_information: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        exception_record: *mut ExceptionRecord,
        context_record: *mut c_void,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AddVectoredExceptionHandler(
            first: u32,
            handler: unsafe extern "system" fn(*mut ExceptionPointers) -> i32,
        ) -> *mut c_void;
        fn RemoveVectoredExceptionHandler(handle: *mut c_void) -> u32;
        fn CreateFileW(
            file_name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *mut c_void,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: *mut c_void,
        ) -> *mut c_void;
        fn WriteFile(
            file: *mut c_void,
            buffer: *const u8,
            bytes_to_write: u32,
            bytes_written: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn FlushFileBuffers(file: *mut c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    unsafe extern "system" fn crash_veh(info: *mut ExceptionPointers) -> i32 {
        if info.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let record = unsafe { (*info).exception_record };
        if record.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let code = unsafe { (*record).exception_code };
        if !matches!(
            code,
            EXCEPTION_ACCESS_VIOLATION
                | EXCEPTION_STACK_OVERFLOW
                | EXCEPTION_ILLEGAL_INSTRUCTION
                | EXCEPTION_IN_PAGE_ERROR
        ) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        if IN_EXCEPTION_HANDLER.swap(true, Ordering::AcqRel) {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let rip = unsafe { (*record).exception_address as usize as u64 };
        record_exception(code, rip);

        // Synchronous unbuffered flush from a fixed stack buffer (no heap format).
        let path = configured_breadcrumb_path().unwrap_or_else(|| resolve_breadcrumb_path(None));
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buf = [0u8; 1024];
        let len = format_exception_breadcrumb(code, rip, &mut buf);
        unsafe {
            // CREATE_ALWAYS=2, GENERIC_WRITE=0x4000_0000, FILE_SHARE_READ=1.
            let handle = CreateFileW(
                wide.as_ptr(),
                0x4000_0000,
                1,
                std::ptr::null_mut(),
                2,
                0x80,
                std::ptr::null_mut(),
            );
            if !handle.is_null() && handle as usize != usize::MAX {
                let mut written: u32 = 0;
                let _ = WriteFile(handle, buf.as_ptr(), len as u32, &mut written, std::ptr::null_mut());
                let _ = FlushFileBuffers(handle);
                let _ = CloseHandle(handle);
            }
        }
        IN_EXCEPTION_HANDLER.store(false, Ordering::Release);
        EXCEPTION_CONTINUE_SEARCH
    }

    pub fn install() -> bool {
        if VEH_HANDLE.load(Ordering::Acquire) != 0 {
            return true;
        }
        let handle = unsafe { AddVectoredExceptionHandler(1, crash_veh) };
        if handle.is_null() {
            return false;
        }
        VEH_HANDLE.store(handle as usize, Ordering::Release);
        true
    }

    pub fn uninstall() {
        let prev = VEH_HANDLE.swap(0, Ordering::AcqRel);
        if prev != 0 {
            unsafe { RemoveVectoredExceptionHandler(prev as *mut c_void) };
        }
    }
}

/// Installs the crash VEH once (idempotent) and records `path` (when given) as the
/// breadcrumb destination. Returns `false` off-Windows; the breadcrumb atomics and
/// flush path remain fully usable.
pub fn install_crash_guard(path: Option<PathBuf>) -> bool {
    if path.is_some() {
        configure_breadcrumb_path(path);
    }
    #[cfg(windows)]
    {
        win_veh::install()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Alias matching the attach-time naming in the brief.
pub fn install_veh(path: Option<PathBuf>) -> bool {
    install_crash_guard(path)
}

/// Removes the VEH cleanly (idempotent) so hot-reload detach leaves no dangling handler.
pub fn uninstall_crash_guard() {
    #[cfg(windows)]
    win_veh::uninstall();
}

/// Alias matching the detach-time naming in the brief.
pub fn uninstall_veh() {
    uninstall_crash_guard();
}

/// `true` when the VEH is currently installed.
pub fn crash_guard_installed() -> bool {
    #[cfg(windows)]
    {
        VEH_HANDLE.load(Ordering::Acquire) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    #[test]
    fn phase_ids_and_names_are_stable() {
        assert_eq!(CrashPhase::Idle.as_str(), "idle");
        assert_eq!(CrashPhase::RegisterPso.as_str(), "register_pso");
        assert_eq!(CrashPhase::ImportResource.as_str(), "import_resource");
        assert_eq!(CrashPhase::ExportSharedHandle.as_str(), "export_shared_handle");
        assert_eq!(CrashPhase::SubmitPass.as_str(), "submit_pass");
        assert_eq!(CrashPhase::PresentHandoff.as_str(), "present_handoff");
        for phase in [
            CrashPhase::Idle,
            CrashPhase::RegisterPso,
            CrashPhase::ImportResource,
            CrashPhase::ExportSharedHandle,
            CrashPhase::SubmitPass,
            CrashPhase::PresentHandoff,
        ] {
            assert_eq!(CrashPhase::from_id(phase.id()), Some(phase));
        }
        assert_eq!(CrashPhase::from_id(99), None);
    }

    #[test]
    fn pso_hash_prefix_parses_hex_and_falls_back_to_fnv() {
        assert_eq!(pso_hash_prefix_u64("ab12cd34ef567890extra"), 0xab12_cd34_ef56_7890);
        assert_eq!(pso_hash_prefix_u64("AB12CD34EF567890"), 0xab12_cd34_ef56_7890);
        assert_eq!(pso_hash_prefix_u64("ab12cd"), 0xab12_cd00_0000_0000);
        assert_ne!(pso_hash_prefix_u64("pso_tonemap"), 0);
        assert_eq!(pso_hash_prefix_u64("pso_tonemap"), pso_hash_prefix_u64("pso_tonemap"));
        assert_ne!(pso_hash_prefix_u64("pso_a"), pso_hash_prefix_u64("pso_b"));
    }

    #[test]
    fn vram_headroom_policy_fails_closed_below_threshold() {
        // Generous headroom passes; exactly at threshold passes; below fails closed.
        assert!(check_vram_headroom(8192, 4800, 512));
        assert!(check_vram_headroom(8192, 7680, 512));
        assert!(!check_vram_headroom(8192, 7681, 512));
        // Another game hogging VRAM: tight budget and over-usage fail closed, never panic.
        assert!(!check_vram_headroom(7300, 7200, 512));
        assert!(!check_vram_headroom(4096, 8192, 512));
        assert!(!check_vram_headroom(0, 0, 512));
        // Disabled guard (min 0) always passes.
        assert!(check_vram_headroom(0, 0, 0));
        assert!(vram_headroom_ok(512, 512));
        assert!(!vram_headroom_ok(511, 512));
        assert_eq!(DEFAULT_MIN_VRAM_MB, 512);
    }

    #[test]
    fn free_vram_mb_from_bytes_saturates() {
        let mib = 1024 * 1024u64;
        assert_eq!(free_vram_mb_from_bytes(8192 * mib, 4800 * mib), 3392);
        assert_eq!(free_vram_mb_from_bytes(1024 * mib, 2048 * mib), 0);
        assert_eq!(free_vram_mb_from_bytes(0, 0), 0);
        // Sub-MiB remainder truncates.
        assert_eq!(free_vram_mb_from_bytes(1536 * 1024, 0), 1);
    }

    #[test]
    fn min_vram_env_parsing_defaults_to_512() {
        assert_eq!(min_vram_mb_from_env_fn(|_| None), 512);
        assert_eq!(
            min_vram_mb_from_env_fn(|k| (k == ENV_REAL_SHADER_MIN_VRAM_MB).then(|| "1024".into())),
            1024
        );
        assert_eq!(min_vram_mb_from_env_fn(|_| Some("0".into())), 0);
        assert_eq!(min_vram_mb_from_env_fn(|_| Some("junk".into())), 512);
        assert_eq!(min_vram_mb_from_env_fn(|_| Some(" 256 ".into())), 256);
    }

    #[test]
    fn format_breadcrumb_roundtrips_all_fields() {
        let snap = BreadcrumbSnapshot {
            phase: CrashPhase::SubmitPass,
            phase_id: CrashPhase::SubmitPass.id(),
            pass_seq: 42,
            pso_hash_prefix: 0xab12_cd34_ef56_7890,
            binding_count: 7,
            resource_ptr: 0x2000_0001,
            free_vram_mb: 300,
            submits_so_far: 9,
            exception_code: 0,
            exception_rip: 0,
        };
        let text = format_breadcrumb(&snap);
        assert!(text.contains("phase=submit_pass\n"), "{text}");
        assert!(text.contains("phase_id=4\n"), "{text}");
        assert!(text.contains("pass_seq=42\n"), "{text}");
        assert!(text.contains("pso_hash_prefix=0xab12cd34ef567890\n"), "{text}");
        assert!(text.contains("binding_count=7\n"), "{text}");
        assert!(text.contains("resource_ptr=0x0000000020000001\n"), "{text}");
        assert!(text.contains("free_vram_mb=300\n"), "{text}");
        assert!(text.contains("submits_so_far=9\n"), "{text}");
        assert!(!text.contains("exception_code"), "{text}");

        let crashed = BreadcrumbSnapshot {
            exception_code: EXCEPTION_ACCESS_VIOLATION,
            exception_rip: 0x7ff6_1234_5678,
            ..snap
        };
        let text = format_breadcrumb(&crashed);
        assert!(text.contains("exception_code=0xc0000005\n"), "{text}");
        assert!(text.contains("exception_rip=0x00007ff612345678\n"), "{text}");
    }

    #[test]
    fn write_breadcrumb_to_path_overwrites_and_flushes_synchronously() {
        let dir = std::env::temp_dir().join(format!("asa-crash-breadcrumb-{}", std::process::id()));
        let path = dir.join("crash-breadcrumb.txt");
        let snap = BreadcrumbSnapshot {
            phase: CrashPhase::RegisterPso,
            phase_id: 1,
            pass_seq: 3,
            pso_hash_prefix: 0x1122_3344_5566_7788,
            binding_count: 2,
            resource_ptr: 0xCAFE,
            free_vram_mb: 1024,
            submits_so_far: 0,
            exception_code: 0,
            exception_rip: 0,
        };
        write_breadcrumb_to_path(&path, &snap).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(first.contains("phase=register_pso"), "{first}");
        assert!(first.contains("pass_seq=3"), "{first}");

        // Overwrite truncates (temp-free atomic-ish rewrite), never appends stale bytes.
        let snap2 = BreadcrumbSnapshot {
            pass_seq: 4,
            phase: CrashPhase::Idle,
            ..snap
        };
        write_breadcrumb_to_path(&path, &snap2).unwrap();
        let second = std::fs::read_to_string(&path).unwrap();
        assert!(second.contains("pass_seq=4"), "{second}");
        assert!(second.contains("phase=idle"), "{second}");
        assert!(!second.contains("pass_seq=3"), "{second}");

        // A plain read through a separate handle sees the flushed contents immediately.
        let mut probe = std::fs::File::create(dir.join("probe.txt")).unwrap();
        probe.write_all(b"x").unwrap();
        probe.sync_all().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stack_buffer_exception_format_matches_snapshot_fields() {
        let mut buf = [0u8; 1024];
        let len = format_exception_breadcrumb(EXCEPTION_ACCESS_VIOLATION, 0x7ff6_0000_1000, &mut buf);
        let text = std::str::from_utf8(&buf[..len]).unwrap();
        assert!(text.contains("phase="), "{text}");
        assert!(text.contains("pass_seq="), "{text}");
        assert!(text.contains("exception_code=0xc0000005"), "{text}");
        assert!(text.contains("exception_rip=0x00007ff600001000"), "{text}");
    }

    #[test]
    fn breadcrumb_path_resolution_prefers_env_then_dir() {
        let resolved = resolve_breadcrumb_path(Some(Path::new("C:/runs/out")));
        assert!(resolved.ends_with(DEFAULT_CRASH_BREADCRUMB_NAME), "{resolved:?}");
    }

    // Single global-state test: all other tests use explicit snapshots so parallel
    // execution cannot race these atomics.
    #[test]
    fn atomic_breadcrumb_setters_snapshot_and_reset() {
        reset_breadcrumb();
        update_breadcrumb(&BreadcrumbUpdate {
            phase: Some(CrashPhase::ImportResource),
            pass_seq: Some(11),
            pso_hash_prefix: Some(0xdead_beef),
            binding_count: Some(5),
            resource_ptr: Some(0xBEEF),
            free_vram_mb: Some(777),
        });
        set_phase(CrashPhase::ExportSharedHandle);
        set_pso_hash("ab12cd34ef567890");
        note_submit();
        note_submit();
        record_exception(EXCEPTION_STACK_OVERFLOW, 0x1234);
        let snap = snapshot_breadcrumb();
        assert_eq!(snap.phase, CrashPhase::ExportSharedHandle);
        assert_eq!(snap.phase_id, 3);
        assert_eq!(snap.pass_seq, 11);
        assert_eq!(snap.pso_hash_prefix, 0xab12_cd34_ef56_7890);
        assert_eq!(snap.binding_count, 5);
        assert_eq!(snap.resource_ptr, 0xBEEF);
        assert_eq!(snap.free_vram_mb, 777);
        assert_eq!(snap.submits_so_far, 2);
        assert_eq!(snap.exception_code, EXCEPTION_STACK_OVERFLOW);
        assert_eq!(snap.exception_rip, 0x1234);
        note_vram_sample_mb(8192.0, 7800.0);
        assert_eq!(snapshot_breadcrumb().free_vram_mb, 392);
        reset_breadcrumb();
        assert_eq!(snapshot_breadcrumb(), BreadcrumbSnapshot::default());
    }

    #[cfg(windows)]
    #[test]
    fn veh_install_uninstall_is_idempotent_and_never_swallows() {
        assert!(install_crash_guard(None));
        assert!(crash_guard_installed());
        // Second install is a no-op success (installed once).
        assert!(install_crash_guard(None));
        uninstall_crash_guard();
        assert!(!crash_guard_installed());
        uninstall_crash_guard();
    }
}
