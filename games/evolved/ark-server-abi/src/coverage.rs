//! Which stock server functions run (Stage 88): the native Rust server's work list and its progress
//! measure (stock functions a session still executes; the rewrite is done for a map when that is 0).
//!
//! A testmap whose name is in `/tmp/arkfix-coverage.arm` arms at preload (arkfix calls
//! `arm_if_requested` after its own hooks are in): an INT3 goes over the first byte of every function
//! the exe's `.eh_frame_hdr` lists. The first time a function runs, the SIGTRAP handler puts its byte
//! back, records the milliseconds since arming and resumes it, so each function traps once (a few
//! microseconds) and every later call runs the original code. Functions whose first byte already
//! differs from the file (arkfix hooks, patched call sites) are left alone. `coverage.req` in the
//! state dir writes `coverage.txt`: a header and one `start size first_hit_ms` line (hex, hex, dec)
//! per function that ran. Measurement only: it arms only under `/srv/ark/testmaps/`, never on a
//! live map, and is never on by default.

pub const COVERAGE_ARM: &str = "/tmp/arkfix-coverage.arm";
pub const COVERAGE_REQ: &str = "coverage.req";
pub const COVERAGE_TXT: &str = "coverage.txt";

/// One function from `.eh_frame_hdr`: start address and length in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Func {
    pub start: u64,
    pub size: u32,
}

/// Parses an `.eh_frame_hdr` (version 1, udata4 count, datarel sdata4 table: what clang and GNU ld
/// write) at `hdr`, reading FDE lengths through `read_i32`. Returns the functions sorted by start.
pub fn parse_eh_frame_hdr(hdr: u64, read_u8: impl Fn(u64) -> u8, read_i32: impl Fn(u64) -> i32) -> Result<Vec<Func>, String> {
    let (ver, ptr_enc, cnt_enc, tab_enc) = (read_u8(hdr), read_u8(hdr + 1), read_u8(hdr + 2), read_u8(hdr + 3));
    if ver != 1 || ptr_enc != 0x1b || cnt_enc != 0x03 || tab_enc != 0x3b {
        return Err(format!("eh_frame_hdr v{ver} encodings {ptr_enc:#x}/{cnt_enc:#x}/{tab_enc:#x} (want 1, 0x1b/0x03/0x3b)"));
    }
    let count = read_i32(hdr + 8) as u32 as u64;
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let loc = i64::from(read_i32(hdr + 12 + i * 8));
        let fde = i64::from(read_i32(hdr + 16 + i * 8));
        // FDE: u32 length, i32 CIE pointer, pcrel sdata4 pc_begin, sdata4 pc_range.
        let size = read_i32((hdr as i64 + fde) as u64 + 12);
        if size > 0 {
            out.push(Func { start: (hdr as i64 + loc) as u64, size: size as u32 });
        }
    }
    out.sort_by_key(|f| f.start);
    Ok(out)
}

/// Index of the function starting exactly at `addr` (binary search; async-signal-safe).
pub fn find_start(funcs: &[Func], addr: u64) -> Option<usize> {
    funcs.binary_search_by_key(&addr, |f| f.start).ok()
}

/// The report header: totals and boot milestones (ms since arming; 0 = not reached).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub funcs: usize,
    pub bytes: u64,
    pub patched: usize,
    pub hit: usize,
    pub hit_bytes: u64,
    pub now_ms: u32,
    pub load_world_ms: u32,
    pub first_tick_ms: u32,
    pub trap_handler_replaced: bool,
}

/// `coverage.txt`: the header line, then `start size first_hit_ms` per function that ran.
pub fn format_report(h: &Header, hits: &[(Func, u32)]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(160 + hits.len() * 24);
    let _ = writeln!(
        s,
        "coverage funcs={} bytes={} patched={} hit={} hit_bytes={} now_ms={} load_world_ms={} first_tick_ms={} trap_handler_replaced={}",
        h.funcs, h.bytes, h.patched, h.hit, h.hit_bytes, h.now_ms, h.load_world_ms, h.first_tick_ms, h.trap_handler_replaced
    );
    for (f, ms) in hits {
        let _ = writeln!(s, "{:x} {:x} {ms}", f.start, f.size);
    }
    s
}

#[cfg(target_os = "linux")]
pub use imp::{arm_if_requested, armed, guard_sigaction, mark_first_tick, mark_load_world, poll_request};

#[cfg(target_os = "linux")]
mod imp {
    use super::{COVERAGE_ARM, COVERAGE_REQ, COVERAGE_TXT, Func, Header, find_start, format_report, parse_eh_frame_hdr};
    use ark_contracts::kv::atomic_write_logged;
    use ark_contracts::paths::resolve_state_dir;
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

    const INT3: u8 = 0xCC;
    const PT_GNU_EH_FRAME: u32 = 0x6474_e550;

    /// `sigaction` as libc exports it (arkfix interposes the symbol, so it hands the real one in).
    pub type SigactionFn = unsafe extern "C" fn(libc::c_int, *const libc::sigaction, *mut libc::sigaction) -> libc::c_int;

    struct Table {
        funcs: Box<[Func]>,
        /// The original first byte of each patched function; `None` when it was left alone.
        orig: Box<[Option<u8>]>,
        /// First-hit milliseconds since arming, plus one (0 = never ran).
        hit_ms: Box<[AtomicU32]>,
    }

    static TABLE: AtomicUsize = AtomicUsize::new(0);
    static ARMED: AtomicBool = AtomicBool::new(false);
    static ARMED_AT_NS: AtomicU64 = AtomicU64::new(0);
    static LOAD_WORLD_MS: AtomicU32 = AtomicU32::new(0);
    static FIRST_TICK_MS: AtomicU32 = AtomicU32::new(0);
    static PATCHED: AtomicUsize = AtomicUsize::new(0);
    static HANDLER_REPLACED: AtomicBool = AtomicBool::new(false);
    static PREV_TRAP: AtomicUsize = AtomicUsize::new(0);
    static PREV_TRAP_FLAGS: AtomicUsize = AtomicUsize::new(0);

    pub fn armed() -> bool {
        ARMED.load(Ordering::Acquire)
    }

    fn mono_ns() -> u64 {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // Async-signal-safe (vDSO).
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
    }

    fn since_arm_ms() -> u32 {
        (mono_ns().saturating_sub(ARMED_AT_NS.load(Ordering::Relaxed)) / 1_000_000).min(u64::from(u32::MAX) - 1) as u32
    }

    /// Marks LoadWorld entry (boot milestone the report splits on).
    pub fn mark_load_world() {
        if armed() {
            let _ = LOAD_WORLD_MS.compare_exchange(0, since_arm_ms() + 1, Ordering::Relaxed, Ordering::Relaxed);
        }
    }

    /// Marks the first game tick: everything that ran before it is boot.
    pub fn mark_first_tick() {
        if armed() {
            let _ = FIRST_TICK_MS.compare_exchange(0, since_arm_ms() + 1, Ordering::Relaxed, Ordering::Relaxed);
        }
    }

    struct ExeLayout {
        eh_frame_hdr: u64,
        text_lo: u64,
        text_hi: u64,
        text_file_off: u64,
    }

    unsafe extern "C" fn phdr_cb(info: *mut libc::dl_phdr_info, _size: libc::size_t, data: *mut c_void) -> libc::c_int {
        let info = unsafe { &*info };
        // The main program comes first, with an empty name.
        if !info.dlpi_name.is_null() && unsafe { *info.dlpi_name } != 0 {
            return 1;
        }
        let out = unsafe { &mut *data.cast::<Option<ExeLayout>>() };
        let mut lay = ExeLayout { eh_frame_hdr: 0, text_lo: 0, text_hi: 0, text_file_off: 0 };
        for i in 0..usize::from(info.dlpi_phnum) {
            let ph = unsafe { &*info.dlpi_phdr.add(i) };
            let base = info.dlpi_addr;
            if ph.p_type == PT_GNU_EH_FRAME {
                lay.eh_frame_hdr = base + ph.p_vaddr;
            }
            if ph.p_type == libc::PT_LOAD && (ph.p_flags & libc::PF_X) != 0 {
                lay.text_lo = base + ph.p_vaddr;
                lay.text_hi = base + ph.p_vaddr + ph.p_memsz;
                lay.text_file_off = ph.p_offset;
            }
        }
        *out = Some(lay);
        1
    }

    fn exe_layout() -> Option<ExeLayout> {
        let mut lay: Option<ExeLayout> = None;
        unsafe { libc::dl_iterate_phdr(Some(phdr_cb), std::ptr::from_mut(&mut lay).cast()) };
        lay.filter(|l| l.eh_frame_hdr != 0 && l.text_hi > l.text_lo)
    }

    fn should_arm() -> bool {
        let Ok(want) = std::fs::read_to_string(COVERAGE_ARM) else { return false };
        let want = want.trim();
        let Some(dir) = resolve_state_dir() else { return false };
        let dir = dir.to_string_lossy();
        !want.is_empty() && dir.starts_with("/srv/ark/testmaps/") && dir.contains(want)
    }

    fn byte_at(addr: u64) -> u8 {
        unsafe { std::ptr::read_volatile(std::ptr::with_exposed_provenance::<u8>(addr as usize)) }
    }

    fn i32_at(addr: u64) -> i32 {
        unsafe { std::ptr::read_unaligned(std::ptr::with_exposed_provenance::<i32>(addr as usize)) }
    }

    fn set_byte(addr: u64, b: u8) {
        unsafe { std::ptr::write_volatile(std::ptr::with_exposed_provenance_mut::<u8>(addr as usize), b) };
    }

    unsafe extern "C" fn on_trap(sig: libc::c_int, info: *mut libc::siginfo_t, uctx: *mut c_void) {
        let t = std::ptr::with_exposed_provenance::<Table>(TABLE.load(Ordering::Acquire));
        if !t.is_null() && !uctx.is_null() {
            let t = unsafe { &*t };
            let uc = unsafe { &mut *uctx.cast::<libc::ucontext_t>() };
            let addr = (uc.uc_mcontext.gregs[libc::REG_RIP as usize] as u64).wrapping_sub(1);
            if let Some(i) = find_start(&t.funcs, addr)
                && let Some(orig) = t.orig[i]
            {
                // Another thread may have put the byte back already; only the INT3 is ever replaced.
                if byte_at(addr) == INT3 {
                    set_byte(addr, orig);
                }
                let _ = t.hit_ms[i].compare_exchange(0, since_arm_ms() + 1, Ordering::Relaxed, Ordering::Relaxed);
                uc.uc_mcontext.gregs[libc::REG_RIP as usize] = addr as i64;
                return;
            }
        }
        // Not one of ours: whatever handled SIGTRAP before.
        let prev = PREV_TRAP.load(Ordering::Acquire);
        if prev != 0 && prev != libc::SIG_DFL && prev != libc::SIG_IGN {
            if (PREV_TRAP_FLAGS.load(Ordering::Relaxed) as libc::c_int & libc::SA_SIGINFO) != 0 {
                let f = std::ptr::with_exposed_provenance::<()>(prev);
                // SAFETY: a handler address the process installed for SIGTRAP with SA_SIGINFO.
                let f: unsafe extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut c_void) = unsafe { std::mem::transmute(f) };
                unsafe { f(sig, info, uctx) };
            } else {
                let f = std::ptr::with_exposed_provenance::<()>(prev);
                // SAFETY: a plain handler address the process installed for SIGTRAP.
                let f: unsafe extern "C" fn(libc::c_int) = unsafe { std::mem::transmute(f) };
                unsafe { f(sig) };
            }
        }
    }

    /// From arkfix's `sigaction` interposer: while armed, a later SIGTRAP handler (the engine's crash
    /// handler) is kept as the one to chain to and ours stays installed. True when it handled the call.
    #[allow(clippy::not_unsafe_ptr_arg_deref)] // hook glue: C callers pass the engine's own pointers; it only forwards or reads them
    pub fn guard_sigaction(act: *const libc::sigaction, oldact: *mut libc::sigaction) -> bool {
        if !armed() {
            return false;
        }
        if !oldact.is_null() {
            let mut prev: libc::sigaction = unsafe { std::mem::zeroed() };
            prev.sa_sigaction = PREV_TRAP.load(Ordering::Acquire);
            prev.sa_flags = PREV_TRAP_FLAGS.load(Ordering::Relaxed) as libc::c_int;
            unsafe { *oldact = prev };
        }
        if !act.is_null() {
            let a = unsafe { *act };
            PREV_TRAP_FLAGS.store(a.sa_flags as usize, Ordering::Relaxed);
            PREV_TRAP.store(a.sa_sigaction, Ordering::Release);
            HANDLER_REPLACED.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Arms coverage when this testmap is named in `/tmp/arkfix-coverage.arm`. Call from the preload's
    /// init, single-threaded, after every hook is in place.
    pub fn arm_if_requested(real_sigaction: Option<SigactionFn>) {
        if armed() || !should_arm() {
            return;
        }
        match arm(real_sigaction) {
            Ok((n, patched)) => eprintln!("arkfix: coverage armed: {patched} of {n} exe functions carry a one-shot INT3"),
            Err(e) => eprintln!("arkfix: coverage not armed: {e}"),
        }
    }

    fn arm(real_sigaction: Option<SigactionFn>) -> Result<(usize, usize), String> {
        let lay = exe_layout().ok_or("no PT_GNU_EH_FRAME / executable PT_LOAD in the main program")?;
        let funcs = parse_eh_frame_hdr(lay.eh_frame_hdr, byte_at, i32_at)?;
        // The file's own bytes: a function whose first byte differs in memory was patched (a hook).
        let file = std::fs::read("/proc/self/exe").map_err(|e| format!("read /proc/self/exe: {e}"))?;
        let file_byte = |addr: u64| file.get((addr - lay.text_lo + lay.text_file_off) as usize).copied();
        let orig: Box<[Option<u8>]> = funcs
            .iter()
            .map(|f| {
                let in_text = f.start >= lay.text_lo && f.start < lay.text_hi;
                let mem = if in_text { byte_at(f.start) } else { 0 };
                (in_text && mem != INT3 && file_byte(f.start) == Some(mem)).then_some(mem)
            })
            .collect();
        drop(file);
        let n = funcs.len();
        let hit_ms: Box<[AtomicU32]> = (0..n).map(|_| AtomicU32::new(0)).collect();
        let page = 4096u64;
        let lo = lay.text_lo & !(page - 1);
        let hi = (lay.text_hi + page - 1) & !(page - 1);
        let text = std::ptr::with_exposed_provenance_mut::<c_void>(lo as usize);
        if unsafe { libc::mprotect(text, (hi - lo) as usize, libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC) } != 0 {
            return Err(format!("mprotect text RWX: {}", std::io::Error::last_os_error()));
        }
        let mut act: libc::sigaction = unsafe { std::mem::zeroed() };
        act.sa_sigaction = on_trap as *const () as usize;
        act.sa_flags = libc::SA_SIGINFO | libc::SA_NODEFER;
        unsafe { libc::sigemptyset(&mut act.sa_mask) };
        let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
        let rc = match real_sigaction {
            Some(f) => unsafe { f(libc::SIGTRAP, &act, &mut old) },
            None => unsafe { libc::sigaction(libc::SIGTRAP, &act, &mut old) },
        };
        if rc != 0 {
            return Err(format!("sigaction SIGTRAP: {}", std::io::Error::last_os_error()));
        }
        PREV_TRAP_FLAGS.store(old.sa_flags as usize, Ordering::Relaxed);
        PREV_TRAP.store(old.sa_sigaction, Ordering::Release);
        let table = Box::leak(Box::new(Table { funcs: funcs.into_boxed_slice(), orig, hit_ms }));
        TABLE.store(std::ptr::from_ref(table).expose_provenance(), Ordering::Release);
        ARMED_AT_NS.store(mono_ns(), Ordering::Relaxed);
        ARMED.store(true, Ordering::Release);
        let mut patched = 0usize;
        for (f, o) in table.funcs.iter().zip(table.orig.iter()) {
            if o.is_some() {
                set_byte(f.start, INT3);
                patched += 1;
            }
        }
        PATCHED.store(patched, Ordering::Relaxed);
        Ok((n, patched))
    }

    /// Game thread, between frames: writes `coverage.txt` (off the game thread) on `coverage.req`.
    pub fn poll_request(dir: &Path) {
        if !armed() || std::fs::remove_file(dir.join(COVERAGE_REQ)).is_err() {
            return;
        }
        let out = dir.join(COVERAGE_TXT);
        let _ = std::thread::Builder::new().name("arkfix-coverage".into()).spawn(move || {
            atomic_write_logged("arkfix", &out, &report_text());
        });
    }

    fn report_text() -> String {
        let t = std::ptr::with_exposed_provenance::<Table>(TABLE.load(Ordering::Acquire));
        if t.is_null() {
            return String::new();
        }
        let t = unsafe { &*t };
        let hits: Vec<(Func, u32)> = t
            .funcs
            .iter()
            .zip(t.hit_ms.iter())
            .filter_map(|(f, h)| {
                let ms = h.load(Ordering::Relaxed);
                (ms != 0).then_some((*f, ms - 1))
            })
            .collect();
        let ms = |a: &AtomicU32| a.load(Ordering::Relaxed).saturating_sub(1);
        let h = Header {
            funcs: t.funcs.len(),
            bytes: t.funcs.iter().map(|f| u64::from(f.size)).sum(),
            patched: PATCHED.load(Ordering::Relaxed),
            hit: hits.len(),
            hit_bytes: hits.iter().map(|(f, _)| u64::from(f.size)).sum(),
            now_ms: since_arm_ms(),
            load_world_ms: ms(&LOAD_WORLD_MS),
            first_tick_ms: ms(&FIRST_TICK_MS),
            trap_handler_replaced: HANDLER_REPLACED.load(Ordering::Relaxed),
        };
        format_report(&h, &hits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny `.eh_frame_hdr` + two FDEs laid out in a byte buffer at address `base`.
    fn image() -> (u64, Vec<u8>) {
        let base = 0x1000u64;
        let mut b = vec![0u8; 0x100];
        b[..4].copy_from_slice(&[1, 0x1b, 0x03, 0x3b]);
        b[8..12].copy_from_slice(&2i32.to_le_bytes());
        // (loc, fde) relative to the header; functions at 0x1080 and 0x1040, unsorted on purpose.
        for (i, (loc, fde)) in [(0x80i32, 0x40i32), (0x40, 0x60)].iter().enumerate() {
            b[12 + i * 8..16 + i * 8].copy_from_slice(&loc.to_le_bytes());
            b[16 + i * 8..20 + i * 8].copy_from_slice(&fde.to_le_bytes());
        }
        b[0x40 + 12..0x40 + 16].copy_from_slice(&0x30i32.to_le_bytes());
        b[0x60 + 12..0x60 + 16].copy_from_slice(&0x10i32.to_le_bytes());
        (base, b)
    }

    #[test]
    fn eh_frame_hdr_lists_functions_sorted_with_sizes() {
        let (base, b) = image();
        let r8 = |a: u64| b[(a - base) as usize];
        let r32 = |a: u64| i32::from_le_bytes(b[(a - base) as usize..(a - base) as usize + 4].try_into().unwrap());
        let f = parse_eh_frame_hdr(base, r8, r32).unwrap();
        assert_eq!(f, vec![Func { start: 0x1040, size: 0x10 }, Func { start: 0x1080, size: 0x30 }]);
        assert_eq!(find_start(&f, 0x1080), Some(1));
        assert_eq!(find_start(&f, 0x1081), None);
    }

    #[test]
    fn eh_frame_hdr_refuses_other_encodings() {
        let (base, mut b) = image();
        b[3] = 0x1b;
        let r8 = |a: u64| b[(a - base) as usize];
        assert!(parse_eh_frame_hdr(base, r8, |_| 0).is_err());
    }

    #[test]
    fn report_lists_each_function_that_ran() {
        let h = Header { funcs: 3, bytes: 96, patched: 2, hit: 1, hit_bytes: 16, now_ms: 5000, load_world_ms: 10, first_tick_ms: 4000, trap_handler_replaced: false };
        let s = format_report(&h, &[(Func { start: 0x645f30, size: 0x10 }, 12)]);
        assert_eq!(s.lines().nth(1), Some("645f30 10 12"));
        assert!(s.starts_with("coverage funcs=3 bytes=96 patched=2 hit=1 hit_bytes=16 now_ms=5000 load_world_ms=10 first_tick_ms=4000"));
    }
}
