//! Offline replay for `openark difftest`: replays captured real server calls (`difftest-rec.bin`,
//! `ark_contracts::difftest`) against a compiled Rust port `.so` in milliseconds, printing the same
//! `difftest.txt` line format that live in-server difftests write.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("difftest_replay only runs on Linux");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
mod linux {
    use ark_contracts::difftest::{RecordedCall, RecordingHeader, decode_recording, hex, this_diff};
    use arkhook::around::{Frame, call_with};
    use std::ffi::{CStr, CString, c_int};
    use std::time::{Duration, Instant};

    /// Header words sent back by the forked child ahead of `*this`: rax, rdx, xmm0, xmm1, port µs.
    const HEAD: usize = 5 * 8;

    fn dlerror() -> String {
        let e = unsafe { libc::dlerror() };
        if e.is_null() { "unknown error".into() } else { unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned() }
    }

    pub fn replay_one(header: &RecordingHeader, call: &RecordedCall, port_fn: usize, timeout_ms: u32) -> (usize, String) {
        let this_len = call.this_before.len();
        let mut aligned = vec![0u128; this_len.div_ceil(16).max(1)];
        let buf_ptr = aligned.as_mut_ptr().cast::<u8>();
        if this_len > 0 {
            // SAFETY: `aligned` has at least `this_len` writable bytes and is 16-byte aligned.
            unsafe { std::ptr::copy_nonoverlapping(call.this_before.as_ptr(), buf_ptr, this_len) };
        }
        let mut frame = Frame::default();
        frame.xmm = call.xmm;
        frame.rdi = if this_len > 0 { buf_ptr as u64 } else { call.regs[0] };
        frame.rsi = call.regs[1];
        frame.rdx = call.regs[2];
        frame.rcx = call.regs[3];
        frame.r8 = call.regs[4];
        frame.r9 = call.regs[5];
        frame.stack = call.stack;

        let mut fds: [c_int; 2] = [0; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return (4, "lost pipe".into());
        }
        let t = Instant::now();
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            child(frame, port_fn, this_len, fds[1]);
        }
        let fork_us = t.elapsed().as_micros();
        unsafe { libc::close(fds[1]) };
        if pid < 0 {
            unsafe { libc::close(fds[0]) };
            return (4, "lost fork".into());
        }
        let (got, timed_out) = read_child(fds[0], HEAD + this_len, Duration::from_millis(u64::from(timeout_ms)));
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
        // Keep `aligned` alive until after the child finished using `buf_ptr` (it already exited).
        let _ = &mut frame;
        let _ = aligned;
        let word = |i: usize| u64::from_le_bytes(got[i * 8..i * 8 + 8].try_into().unwrap_or_default());
        let ret_s = header.ret.bytes(call.ret_rax, call.ret_rdx, call.ret_xmm0, call.ret_xmm1);
        let ret_p = header.ret.bytes(word(0), word(1), word(2), word(3));
        let this_p = &got[HEAD..];
        let times = format!("fork_us={fork_us} port_us={} stock_us={}", word(4), call.stock_us);
        if ret_s == ret_p && call.this_after.as_slice() == this_p {
            return (0, format!("same {} {times}", hex(&ret_s)));
        }
        let ret = if ret_s == ret_p { "ret=same".to_string() } else { format!("ret={}/{}", hex(&ret_s), hex(&ret_p)) };
        (1, format!("diff {ret} this={} {times}", this_diff(&call.this_after, this_p)))
    }

    pub fn replay_all(header: &RecordingHeader, calls: &[RecordedCall], port_fn: usize, timeout_ms: u32) -> ([u32; 5], Vec<String>) {
        let mut counts = [0u32; 5];
        let mut lines = Vec::with_capacity(calls.len());
        for (i, c) in calls.iter().enumerate() {
            let (kind, line) = replay_one(header, c, port_fn, timeout_ms);
            counts[kind] += 1;
            lines.push(format!("call {} {line}", i + 1));
        }
        (counts, lines)
    }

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
        if this_len > 0 && frame.rdi != 0 {
            let bytes = unsafe { std::slice::from_raw_parts(std::ptr::with_exposed_provenance::<u8>(frame.rdi as usize), this_len) };
            buf.extend_from_slice(bytes);
        }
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

    /// Reads up to `want` bytes from the child; returns `(bytes, timed_out)`.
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

    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.len() < 3 {
            eprintln!("usage: difftest_replay <recording.bin> <port.so> <symbol> [--timeout-ms 2000]");
            return 2;
        }
        let rec_path = &args[0];
        let so_path = &args[1];
        let symbol = &args[2];
        let timeout_ms: u32 = args
            .windows(2)
            .find(|w| w[0] == "--timeout-ms")
            .and_then(|w| w[1].parse().ok())
            .unwrap_or(2000);

        let raw = match std::fs::read(rec_path) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("difftest_replay: read {rec_path}: {e}");
                return 1;
            }
        };
        let (header, calls) = match decode_recording(&raw) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("difftest_replay: decode {rec_path}: {e}");
                return 1;
            }
        };
        let (Ok(c_so), Ok(c_sym)) = (CString::new(so_path.as_str()), CString::new(symbol.as_str())) else {
            eprintln!("difftest_replay: invalid path or symbol");
            return 1;
        };
        let lib = unsafe { libc::dlopen(c_so.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            eprintln!("difftest_replay: dlopen {so_path}: {}", dlerror());
            return 1;
        }
        let port_fn = unsafe { libc::dlsym(lib, c_sym.as_ptr()) } as usize;
        if port_fn == 0 {
            unsafe { libc::dlclose(lib) };
            eprintln!("difftest_replay: no symbol {symbol} in {so_path}");
            return 1;
        }
        let t0 = Instant::now();
        let (counts, lines) = replay_all(&header, &calls, port_fn, timeout_ms);
        unsafe { libc::dlclose(lib) };
        println!(
            "# difftest addr={:#x} symbol={} ret={:?} this={:#x} seen={} compared={} secs={:.3} mode=replay",
            header.addr,
            symbol,
            header.ret,
            header.this_len,
            calls.len(),
            calls.len(),
            t0.elapsed().as_secs_f64()
        );
        for l in &lines {
            println!("{l}");
        }
        if !calls.is_empty() && counts[0] == calls.len() as u32 { 0 } else { 1 }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use ark_contracts::difftest::Ret;
        use game_toolkit::call::fn_addr;

        extern "C" fn good_delta(this: *const u8, network_time: f64, time_until: bool) -> f64 {
            let now = unsafe { this.add(8).cast::<f64>().read_unaligned() };
            let d = if time_until { network_time - now } else { now - network_time };
            if 0.0 <= d { d } else { 0.0 }
        }

        extern "C" fn wrong_delta(this: *const u8, network_time: f64, time_until: bool) -> f64 {
            let now = unsafe { this.cast::<f64>().read_unaligned() };
            let d = if time_until { network_time - now } else { now - network_time };
            if 0.0 <= d { d } else { 0.0 }
        }

        extern "C" fn mutating_delta(this: *mut u8, network_time: f64, time_until: bool) -> f64 {
            unsafe { *this = 0x99 };
            good_delta(this, network_time, time_until)
        }

        extern "C" fn crashing_port(_this: *const u8, _network_time: f64, _time_until: bool) -> f64 {
            unsafe { libc::raise(libc::SIGSEGV) };
            0.0
        }

        #[test]
        fn replays_same_diff_mutation_and_crash() {
            let mut obj = vec![0u8; 16];
            obj[8..16].copy_from_slice(&100.0f64.to_le_bytes());
            let header = RecordingHeader { addr: 0xedd620, this_len: 16, ret: Ret::F64 };
            let mut xmm = [[0u64; 2]; 8];
            xmm[0][0] = 92.5f64.to_bits();
            let call = RecordedCall {
                regs: [0xdeadbeef, 0, 0, 0, 0, 0],
                xmm,
                stack: [0; 8],
                ret_rax: 0,
                ret_rdx: 0,
                ret_xmm0: 7.5f64.to_bits(),
                ret_xmm1: 0,
                stock_us: 1,
                this_before: obj.clone(),
                this_after: obj,
            };

            let (c, lines) = replay_all(&header, std::slice::from_ref(&call), fn_addr(good_delta as extern "C" fn(*const u8, f64, bool) -> f64), 1000);
            assert_eq!(c, [1, 0, 0, 0, 0], "good port matches: {lines:?}");
            assert!(lines[0].starts_with("call 1 same "));

            let (c, lines) = replay_all(&header, std::slice::from_ref(&call), fn_addr(wrong_delta as extern "C" fn(*const u8, f64, bool) -> f64), 1000);
            assert_eq!(c, [0, 1, 0, 0, 0], "wrong offset differs: {lines:?}");
            assert!(lines[0].contains("ret="));

            let (c, lines) = replay_all(&header, std::slice::from_ref(&call), fn_addr(mutating_delta as extern "C" fn(*mut u8, f64, bool) -> f64), 1000);
            assert_eq!(c, [0, 1, 0, 0, 0], "unexpected *this write caught: {lines:?}");
            assert!(lines[0].contains("this=0x0:00/99"));

            let (c, lines) = replay_all(&header, std::slice::from_ref(&call), fn_addr(crashing_port as extern "C" fn(*const u8, f64, bool) -> f64), 1000);
            assert_eq!(c, [0, 0, 1, 0, 0], "segfault caught: {lines:?}");
            assert!(lines[0].contains("crash 11"));
        }
    }
}

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::run());
}
