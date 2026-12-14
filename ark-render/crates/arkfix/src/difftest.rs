//! `difftest.req` in a testmap's state dir (`ark_contracts::difftest`, `openark difftest`): runs a
//! server function and a Rust port of it on the same real calls and writes what differs. The
//! function's start jumps to an around stub (`arkhook::around`); on a compared call the server
//! forks, the child runs the port on the copied state and pipes back its result and the bytes of
//! `*this`, the parent runs the stock function as always and compares. The port never runs in the
//! server itself, so a wrong, crashing or hanging port costs one child process and the game goes on
//! with the stock result. Each compared call pauses the calling thread for one fork (measured as
//! `fork_us`). Testmaps only; the run ends after its calls or seconds, or at arkfix deactivation,
//! and the function goes back to running unhooked.
use crate::hook::Prologue;
use crate::hook::around::{Frame, around_stub, call_with};
use crate::hotswap::attach_hook;
use ark_contracts::difftest::{DIFFTEST_DONE, DIFFTEST_REC_BIN, DIFFTEST_TXT, RecordedCall, RecordingHeader, Request, encode_recording, hex, this_diff};
use ark_contracts::kv::{atomic_write, atomic_write_bytes};
use std::ffi::{CStr, CString, c_int, c_void};
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The original function (published by the hook before it goes live).
static ORIG: AtomicUsize = AtomicUsize::new(0);
static RUN: Mutex<Option<Run>> = Mutex::new(None);

/// What the child sends back ahead of `*this`: rax, rdx, xmm0, xmm1 (low 8 bytes), port µs.
const HEAD: usize = 5 * 8;
/// `*this` bytes compared at most.
const MAX_THIS: usize = 1 << 16;

struct Run {
    req: Request,
    prologue: &'static [u8],
    port_fn: usize,
    lib: usize,
    t0: Instant,
    seen: u32,
    compared: u32,
    /// same, diff, crash, hang, lost
    counts: [u32; 5],
    lines: Vec<String>,
    recorded: Vec<RecordedCall>,
}

fn dlerror() -> String {
    let e = unsafe { libc::dlerror() };
    if e.is_null() { "unknown error".into() } else { unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned() }
}

/// A new request (from the game-mode tick, testmaps only). Every line it ends with starts with
/// [`DIFFTEST_DONE`] and the port's path, which the runner makes unique per run.
pub fn start(body: &str) {
    let port = body.lines().find_map(|l| l.trim().strip_prefix("port ")).unwrap_or("-").trim().to_string();
    if let Err(e) = try_start(body) {
        eprintln!("{DIFFTEST_DONE}{port}: refused, {e}");
    }
}

fn try_start(body: &str) -> Result<(), String> {
    let req = Request::parse(body)?;
    let mut g = RUN.lock().unwrap_or_else(|e| e.into_inner());
    if g.is_some() {
        return Err("a run is already going".into());
    }
    let (lib, port_fn) = if req.record {
        (0usize, 0usize)
    } else {
        let (Ok(path), Ok(sym)) = (CString::new(req.port.clone()), CString::new(req.symbol.clone())) else {
            return Err("bad port path or symbol".into());
        };
        let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            return Err(dlerror());
        }
        let port_fn = unsafe { libc::dlsym(lib, sym.as_ptr()) } as usize;
        if port_fn == 0 {
            unsafe { libc::dlclose(lib) };
            return Err(format!("no {} in the port", req.symbol));
        }
        (lib.expose_provenance(), port_fn)
    };
    let stub = match around_stub(around) {
        Ok((stub, _)) => stub,
        Err(e) => {
            if lib != 0 {
                unsafe { libc::dlclose(std::ptr::with_exposed_provenance_mut::<c_void>(lib)) };
            }
            return Err(e);
        }
    };
    let prologue: &'static [u8] = Box::leak(req.prologue.clone().into_boxed_slice());
    let (addr, symbol, calls, port, record) = (req.addr, req.symbol.clone(), req.calls, req.port.clone(), req.record);
    *g = Some(Run { req, prologue, port_fn, lib, t0: Instant::now(), seen: 0, compared: 0, counts: [0; 5], lines: Vec::new(), recorded: Vec::new() });
    drop(g);
    if let Err(e) = unsafe { attach_hook(addr, &Prologue(prologue), stub, &ORIG) } {
        if let Some(r) = RUN.lock().unwrap_or_else(|e| e.into_inner()).take()
            && r.lib != 0
        {
            unsafe { libc::dlclose(std::ptr::with_exposed_provenance_mut::<c_void>(r.lib)) };
        }
        return Err(e);
    }
    if record {
        eprintln!("arkfix: difftest started, {port}: recording {calls} calls at {addr:#x}");
    } else {
        eprintln!("arkfix: difftest started, {port}: comparing {symbol} with the function at {addr:#x}, {calls} calls");
    }
    Ok(())
}

/// From the game-mode tick: ends a run that has its calls or ran out of time.
pub fn poll(dir: &Path) {
    let due = RUN.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|r| r.compared >= r.req.calls || r.t0.elapsed() >= Duration::from_secs(u64::from(r.req.secs)));
    if due {
        finish(Some(dir));
    }
}

/// arkfix deactivation: the function must stop jumping into this generation.
pub fn deactivate() {
    finish(None);
}

fn finish(dir: Option<&Path>) {
    let Some(run) = RUN.lock().unwrap_or_else(|e| e.into_inner()).take() else { return };
    // Re-hooking to the original makes the function run as if never hooked.
    let restored = unsafe { attach_hook(run.req.addr, &Prologue(run.prologue), ORIG.load(Ordering::Acquire), &ORIG) };
    // The port only ever ran in forked children.
    if run.lib != 0 {
        unsafe { libc::dlclose(std::ptr::with_exposed_provenance_mut::<c_void>(run.lib)) };
    }
    let Some(dir) = dir else { return };
    let r = &run.req;
    let unhook = restored.err().map(|e| format!(" (unhooking failed: {e})")).unwrap_or_default();
    if r.record {
        let header = RecordingHeader { addr: r.addr as u64, this_len: r.this.min(MAX_THIS) as u32, ret: r.ret };
        let bytes = encode_recording(&header, &run.recorded);
        let out = dir.join(DIFFTEST_REC_BIN);
        let written = atomic_write_bytes(&out, &bytes).map(|()| out.display().to_string()).unwrap_or_else(|e| format!("not written: {e}"));
        eprintln!("{DIFFTEST_DONE}{}: recorded {} calls ({} bytes) -> {written}{unhook}", r.port, run.recorded.len(), bytes.len());
        return;
    }
    let mut text = format!(
        "# difftest addr={:#x} symbol={} ret={:?} this={:#x} seen={} compared={} secs={:.1}\n",
        r.addr,
        r.symbol,
        r.ret,
        r.this,
        run.seen,
        run.compared,
        run.t0.elapsed().as_secs_f64()
    );
    for l in &run.lines {
        text.push_str(l);
        text.push('\n');
    }
    let out = dir.join(DIFFTEST_TXT);
    let [same, diff, crash, hang, lost] = run.counts;
    let written = atomic_write(&out, &text).map(|()| out.display().to_string()).unwrap_or_else(|e| format!("not written: {e}"));
    eprintln!("{DIFFTEST_DONE}{}: {} calls, {same} same, {diff} differ, {crash} crashed, {hang} hung, {lost} lost -> {written}{unhook}", r.port, run.compared);
}

extern "C" fn around(frame: *mut Frame) {
    let f = unsafe { &mut *frame };
    let orig = ORIG.load(Ordering::Acquire);
    // A recursive call, another thread mid-compare, or no run: just the stock function.
    let Ok(mut g) = RUN.try_lock() else { return unsafe { call_with(f, orig) } };
    let Some(run) = g.as_mut().filter(|r| r.compared < r.req.calls) else { return unsafe { call_with(f, orig) } };
    run.seen += 1;
    if run.seen % run.req.every != 0 {
        return unsafe { call_with(f, orig) };
    }
    run.compared += 1;
    if run.req.record {
        let rec = record_call(run, f, orig);
        run.recorded.push(rec);
        return;
    }
    let (kind, line) = compare(run, f, orig);
    run.counts[kind] += 1;
    run.lines.push(format!("call {} {line}", run.compared));
}

/// Captures input registers, `*this` before, stock execution, return registers, and `*this` after.
fn record_call(run: &Run, f: &mut Frame, orig: usize) -> RecordedCall {
    let this_len = if f.rdi == 0 { 0 } else { run.req.this.min(MAX_THIS) };
    let input = *f;
    let this_before = this_bytes(input.rdi, this_len).to_vec();
    let t = Instant::now();
    unsafe { call_with(f, orig) };
    let stock_us = t.elapsed().as_micros() as u64;
    let this_after = this_bytes(input.rdi, this_len).to_vec();
    RecordedCall {
        regs: [input.rdi, input.rsi, input.rdx, input.rcx, input.r8, input.r9],
        xmm: input.xmm,
        stack: input.stack,
        ret_rax: f.ret_rax,
        ret_rdx: f.ret_rdx,
        ret_xmm0: f.xmm[0][0],
        ret_xmm1: f.xmm[1][0],
        stock_us,
        this_before,
        this_after,
    }
}

fn this_bytes(rdi: u64, len: usize) -> &'static [u8] {
    if rdi == 0 || len == 0 {
        return &[];
    }
    // SAFETY: `rdi` is the object the function runs on; the request sized it from the map.
    unsafe { std::slice::from_raw_parts(std::ptr::with_exposed_provenance::<u8>(rdi as usize), len) }
}

/// Runs the port in a forked child and the stock function here; returns (count index, line).
fn compare(run: &Run, f: &mut Frame, orig: usize) -> (usize, String) {
    let this_len = if f.rdi == 0 { 0 } else { run.req.this.min(MAX_THIS) };
    let mut fds: [c_int; 2] = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        unsafe { call_with(f, orig) };
        return (4, "lost pipe".into());
    }
    let input = *f;
    let t = Instant::now();
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        child(input, run.port_fn, this_len, fds[1]);
    }
    let fork_us = t.elapsed().as_micros();
    unsafe { libc::close(fds[1]) };
    if pid < 0 {
        unsafe { libc::close(fds[0]) };
        unsafe { call_with(f, orig) };
        return (4, "lost fork".into());
    }
    let t = Instant::now();
    unsafe { call_with(f, orig) };
    let stock_us = t.elapsed().as_micros();
    let (got, timed_out) = read_child(fds[0], HEAD + this_len, Duration::from_millis(u64::from(run.req.timeout_ms)));
    unsafe { libc::close(fds[0]) };
    if timed_out {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    let mut status: c_int = 0;
    unsafe { libc::waitpid(pid, &mut status, 0) };
    if got.len() < HEAD + this_len {
        if libc::WIFSIGNALED(status) && (!timed_out || libc::WTERMSIG(status) != libc::SIGKILL) {
            return (2, format!("crash {}", libc::WTERMSIG(status)));
        }
        return if !timed_out && got.is_empty() && libc::WIFEXITED(status) { (4, "lost exit".into()) } else { (3, "hang".into()) };
    }
    let word = |i: usize| u64::from_le_bytes(got[i * 8..i * 8 + 8].try_into().unwrap_or_default());
    let (ret_s, ret_p) = (run.req.ret.bytes(f.ret_rax, f.ret_rdx, f.xmm[0][0], f.xmm[1][0]), run.req.ret.bytes(word(0), word(1), word(2), word(3)));
    let this_s = this_bytes(input.rdi, this_len);
    let this_p = &got[HEAD..];
    let times = format!("fork_us={fork_us} port_us={} stock_us={stock_us}", word(4));
    if ret_s == ret_p && this_s == this_p {
        return (0, format!("same {} {times}", hex(&ret_s)));
    }
    let ret = if ret_s == ret_p { "ret=same".to_string() } else { format!("ret={}/{}", hex(&ret_s), hex(&ret_p)) };
    (1, format!("diff {ret} this={} {times}", this_diff(this_s, this_p)))
}

/// The forked child: run the port, send back the result and `*this`, exit without running any of
/// the server's exit or crash handling.
fn child(mut frame: Frame, port_fn: usize, this_len: usize, fd: c_int) -> ! {
    unsafe {
        for sig in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT] {
            libc::signal(sig, libc::SIG_DFL);
        }
        // PR_SET_DUMPABLE=0 skips Linux core_pattern pipes (systemd-coredump ignores RLIMIT_CORE=0 and delays exit ~2 s).
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::setrlimit(libc::RLIMIT_CORE, &none);
    }
    let t = Instant::now();
    unsafe { call_with(&mut frame, port_fn) };
    let us = t.elapsed().as_micros() as u64;
    let mut buf = Vec::with_capacity(HEAD + this_len);
    for w in [frame.ret_rax, frame.ret_rdx, frame.xmm[0][0], frame.xmm[1][0], us] {
        buf.extend(w.to_le_bytes());
    }
    buf.extend_from_slice(this_bytes(frame.rdi, this_len));
    let mut at = 0;
    while at < buf.len() {
        let n = unsafe { libc::write(fd, buf[at..].as_ptr().cast(), buf.len() - at) };
        if n <= 0 {
            break;
        }
        at += n as usize;
    }
    unsafe { libc::_exit(0) }
}

/// Reads up to `want` bytes from the child until it closes the pipe or `timeout` passes.
fn read_child(fd: c_int, want: usize, timeout: Duration) -> (Vec<u8>, bool) {
    let deadline = Instant::now() + timeout;
    let mut buf = vec![0u8; want];
    let mut at = 0;
    let mut timed_out = false;
    while at < want {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            timed_out = true;
            break;
        }
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let r = unsafe { libc::poll(&mut p, 1, left.as_millis().max(1) as c_int) };
        if r == 0 {
            timed_out = true;
            break;
        }
        if r < 0 {
            break;
        }
        let n = unsafe { libc::read(fd, buf[at..].as_mut_ptr().cast(), want - at) };
        if n <= 0 {
            break;
        }
        at += n as usize;
    }
    buf.truncate(at);
    (buf, timed_out)
}
