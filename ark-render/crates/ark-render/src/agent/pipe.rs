//! Named-pipe transport for the agent channel: one JSON line in, one JSON line out, per
//! connection, on the `ark-agent-pipe` thread. Requests are queued for the game thread
//! (`super::on_game_tick`); the pipe thread only frames lines and waits for the answer.
//! A hot-swap (`host::is_deactivated`) ends the wait at once with a retry error instead of
//! leaving the caller blocked on a game thread that no longer polls this payload's queue.

use super::{Route, enqueue_job, hello_response, op_name, pid, req_timeout, route};
use ark_contracts::agent::{AgentRequest, AgentResponse, pipe_name};
use core::ffi::c_void;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const MAX_LINE: usize = 1 << 20;

/// Splits a byte buffer into complete `\n`-terminated lines (keeps any partial tail).
pub fn split_lines(buf: &mut Vec<u8>) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        let mut line: Vec<u8> = buf.drain(..=pos).collect();
        line.pop(); // \n
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        out.push(String::from_utf8_lossy(&line).into_owned());
    }
    out
}

fn handle_line(line: &str) -> AgentResponse {
    let req: AgentRequest = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => return AgentResponse::err(format!("bad request JSON ({e}); expected one {{\"op\":...}} line")),
    };
    if matches!(route(&req), Route::PipeHello) {
        // Transport-level probe: answered here so liveness works even mid-load.
        return hello_response();
    }
    let op = op_name(&req);
    let wait = req_timeout(&req);
    let rx = match enqueue_job(req) {
        Ok(rx) => rx,
        Err(e) => return AgentResponse::err(format!("{op} was not queued ({e}); retry in a moment")),
    };
    // The game thread answers at the request deadline itself; wait a little longer (`grace`) so
    // its own (more specific) timeout reply wins the race.
    await_answer(&rx, op, wait, Duration::from_secs(5), crate::host::is_deactivated)
}

/// Waits for the game thread's answer in 250 ms slices. A hot-swap stops the old payload's
/// game-thread polling, so a request it held would never be answered: the live `game join`
/// on 2026-12-13 reached the world at +77 s, then a swap at +236 s left its pipe waiting until
/// "timed out after 296000 ms". `deactivated` ends the wait at once with a retry error.
/// Waits `wait + grace` in total; the timeout error names `wait` (the request's own budget).
pub fn await_answer(rx: &mpsc::Receiver<AgentResponse>, op: &str, wait: Duration, grace: Duration, deactivated: impl Fn() -> bool) -> AgentResponse {
    let until = Instant::now() + wait + grace;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return AgentResponse::err(format!(
                "timed out after {} ms waiting for the game thread (op {op}); the game may be loading — retry",
                wait.as_millis()
            ));
        }
        match rx.recv_timeout(left.min(Duration::from_millis(250))) {
            Ok(resp) => return resp,
            Err(mpsc::RecvTimeoutError::Disconnected) => return swapped(op),
            Err(mpsc::RecvTimeoutError::Timeout) if deactivated() => return swapped(op),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The answer for work a hot-swap cut short (the new payload serves the same pipe name).
pub fn swapped(op: &str) -> AgentResponse {
    AgentResponse::err(format!("the OpenARK payload was swapped while {op} ran; the new payload is serving the pipe — check `game state` and retry"))
}

// ---- Named pipe server (kernel32 FFI declared locally, as in bench/autojoin.rs) ----

#[repr(C)]
struct Overlapped {
    internal: usize,
    internal_high: usize,
    offset: u32,
    offset_high: u32,
    event: *mut c_void,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(name: *const u16, mode: u32, pipe_mode: u32, max_instances: u32, out_buf: u32, in_buf: u32, timeout: u32, security: *const c_void) -> *mut c_void;
    fn ConnectNamedPipe(pipe: *mut c_void, overlapped: *mut Overlapped) -> i32;
    fn DisconnectNamedPipe(pipe: *mut c_void) -> i32;
    #[link_name = "ReadFile"]
    fn AgentReadFile(file: *mut c_void, buf: *mut u8, to_read: u32, read: *mut u32, overlapped: *mut c_void) -> i32; // LPOVERLAPPED; same shape as loadfix/file_index.rs ReadFile
    #[link_name = "WriteFile"]
    fn AgentWriteFile(file: *mut c_void, buf: *const u8, to_write: u32, written: *mut u32, overlapped: *mut Overlapped) -> i32;
    fn CreateEventW(sec: *const c_void, manual_reset: i32, initial: i32, name: *const u16) -> *mut c_void;
    fn CancelIoEx(file: *mut c_void, overlapped: *mut Overlapped) -> i32;
    fn GetOverlappedResult(file: *mut c_void, overlapped: *mut Overlapped, transfer: *mut u32, wait: i32) -> i32;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

fn wait_op(event: *mut c_void) -> bool {
    // 250 ms slices so a hot-swap deactivation is noticed promptly.
    loop {
        if crate::host::is_deactivated() {
            return false;
        }
        let r = unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(event, 250) };
        if r == 0 {
            return true;
        }
        if r != 258 {
            return false; // WAIT_TIMEOUT is 258; anything else is a failure/abandon
        }
    }
}

fn finish_op(pipe: *mut c_void, ov: &mut Overlapped) -> Option<u32> {
    let mut done = 0u32;
    if unsafe { GetOverlappedResult(pipe, ov, &mut done, 0) } != 0 {
        Some(done)
    } else {
        None
    }
}

fn last_error() -> u32 {
    unsafe { windows_sys::Win32::Foundation::GetLastError() }
}

/// Waits an overlapped op to completion; None on failure, disconnect, or deactivation.
fn op_result(pipe: *mut c_void, ov: &mut Overlapped, event: *mut c_void, started: i32) -> Option<u32> {
    if started != 0 {
        return finish_op(pipe, ov);
    }
    if last_error() != 997 {
        // ERROR_IO_PENDING
        return None;
    }
    if !wait_op(event) {
        unsafe { CancelIoEx(pipe, ov) };
        return None;
    }
    finish_op(pipe, ov)
}

pub(super) fn serve_loop() {
    let name = pipe_name(pid());
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    while !crate::host::is_deactivated() {
        let pipe = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                0x4000_0000 | 3, // FILE_FLAG_OVERLAPPED | PIPE_ACCESS_DUPLEX
                0,               // PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT
                4,               // max instances
                64 * 1024,
                64 * 1024,
                5000,
                std::ptr::null(),
            )
        };
        if pipe.is_null() || pipe as usize == usize::MAX {
            crate::log("agent: CreateNamedPipeW failed; pipe thread exiting");
            return;
        }
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event };
        let connected = unsafe { ConnectNamedPipe(pipe, &mut ov) };
        let ok = if connected != 0 {
            true
        } else {
            match last_error() {
                535 => true, // ERROR_PIPE_CONNECTED: a client beat us to it
                997 => wait_op(event) && finish_op(pipe, &mut ov).is_some(), // ERROR_IO_PENDING
                _ => false,
            }
        };
        if !ok {
            unsafe {
                CancelIoEx(pipe, &mut ov);
                CloseHandle(pipe);
                CloseHandle(event);
            }
            if crate::host::is_deactivated() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        serve_client(pipe, event);
        unsafe {
            DisconnectNamedPipe(pipe);
            CloseHandle(pipe);
            CloseHandle(event);
        }
    }
}

fn serve_client(pipe: *mut c_void, event: *mut c_void) {
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event };
        let started = unsafe { AgentReadFile(pipe, chunk.as_mut_ptr(), chunk.len() as u32, std::ptr::null_mut(), std::ptr::from_mut(&mut ov).cast()) };
        let n = match op_result(pipe, &mut ov, event, started) {
            Some(n) => n as usize,
            None => return,
        };
        if n == 0 {
            return; // EOF: client closed the pipe
        }
        pending.extend_from_slice(&chunk[..n]);
        if pending.len() > MAX_LINE {
            write_line(pipe, event, &AgentResponse::err("request line too large"));
            return;
        }
        for line in split_lines(&mut pending) {
            if line.trim().is_empty() {
                continue;
            }
            let resp = handle_line(&line);
            if !write_line(pipe, event, &resp) {
                return;
            }
        }
    }
}

fn write_line(pipe: *mut c_void, event: *mut c_void, resp: &AgentResponse) -> bool {
    let mut text = serde_json::to_string(resp).unwrap_or_else(|_| "{}".into());
    text.push('\n');
    let bytes = text.as_bytes();
    let mut written_total = 0usize;
    while written_total < bytes.len() {
        let mut ov = Overlapped { internal: 0, internal_high: 0, offset: 0, offset_high: 0, event };
        let started = unsafe { AgentWriteFile(pipe, bytes[written_total..].as_ptr(), (bytes.len() - written_total) as u32, std::ptr::null_mut(), &mut ov) };
        let n = match op_result(pipe, &mut ov, event, started) {
            Some(n) => n as usize,
            None => return false,
        };
        if n == 0 {
            return false;
        }
        written_total += n;
    }
    true
}

