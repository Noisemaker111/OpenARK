//! In-process test, reflection & `sim.sock` JSON-RPC harness for warm Linux testmaps.
//! Chains a sibling `liblivemods.so` when present so testmaps run full server features (`dino_collision`,
//! `live_settings`, etc.) alongside `sim.sock`, `rcon-exec.req`, and `modtest.req`.
#![cfg(target_os = "linux")]

mod modtest;
mod rcon;
mod sim_rpc;
mod sim_rpc_ops;

use ark_contracts::kv::{atomic_write_logged, json_escape, json_get_str, now_unix_s};
use ark_contracts::paths::{MODHARNESS_READY, MODTEST_REQ, RCON_EXEC_READY, RCON_EXEC_REQ, RCON_EXEC_RES};
use ark_server_abi::dso_chain::LivemodsChain;
use ark_server_abi::watch::DirWatch;
use rcon::{CachedClass, exec_command};
use sim_rpc::SimRpcHost;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_char};
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct HarnessState {
    dir: PathBuf,
    watch: DirWatch,
    last_poll: Option<Instant>,
    announced: bool,
    reload_seq: u64,
    cls_cache: HashMap<usize, CachedClass>,
    sim_rpc: Option<SimRpcHost>,
    chain: LivemodsChain,
}

thread_local! {
    static STATE: RefCell<Option<HarnessState>> = const { RefCell::new(None) };
}

/// Sentinel symbol checked by `LivemodsChain` so `modharness` never chains recursively into itself.
#[unsafe(no_mangle)]
pub extern "C" fn openark_modharness_marker() -> u32 {
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn livemods_tick_v2(dir: *const c_char, game_mode: usize) {
    if dir.is_null() {
        return;
    }
    let Ok(d) = unsafe { CStr::from_ptr(dir) }.to_str() else { return };
    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let st = guard.get_or_insert_with(|| HarnessState::new(PathBuf::from(d)));
        st.chain.tick(dir, game_mode);
        if !st.announced {
            st.announced = true;
            let info = format!(
                "{{\"pid\":{},\"ts\":{},\"version\":\"modharness-2\",\"sim_sock\":{}}}\n",
                std::process::id(),
                now_unix_s(),
                st.sim_rpc.is_some()
            );
            atomic_write_logged("modharness", &st.dir.join(RCON_EXEC_READY), &info);
            atomic_write_logged("modharness", &st.dir.join(MODHARNESS_READY), &info);
            eprintln!("modharness: ready in {} (pid {})", st.dir.display(), std::process::id());
        }
    });
    drain_sim_released(|rpc, cache, chain_path, chain_err| rpc.drain_tick(game_mode, cache, chain_path, chain_err));
    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(st) = guard.as_mut() else { return };
        let now = Instant::now();
        if st.watch.needs_polling() && st.last_poll.is_some_and(|t| now.duration_since(t) < Duration::from_millis(50)) {
            return;
        }
        if !st.watch.needs_polling() && st.last_poll.is_some_and(|t| now.duration_since(t) < Duration::from_millis(20)) {
            return;
        }
        st.last_poll = Some(now);
        let ch = st.watch.drain();
        if ch.has(RCON_EXEC_REQ) {
            handle_rcon_exec(st, game_mode);
        }
        if ch.has(MODTEST_REQ) {
            modtest::handle_modtest(&st.dir, &mut st.reload_seq, &mut st.cls_cache, game_mode);
        }
    });
}

impl HarnessState {
    fn new(dir: PathBuf) -> Self {
        let sim_rpc = match SimRpcHost::start(&dir) {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("modharness: sim.sock start failed: {e}");
                None
            }
        };
        HarnessState {
            watch: DirWatch::new(&dir),
            chain: LivemodsChain::new(dir.clone()),
            dir,
            last_poll: None,
            announced: false,
            reload_seq: 0,
            cls_cache: HashMap::with_capacity(512),
            sim_rpc,
        }
    }
}

/// Runs the sim calls with STATE released: one that reaches a server RPC (`ServerGlobalCommand`
/// -> arkfix -> `livemods_command_v2`) re-enters this library, which aborted the server on a
/// RefCell double borrow (Dec 14, `sim run client-skew`).
fn drain_sim_released(drain: impl FnOnce(&mut SimRpcHost, &mut HashMap<usize, CachedClass>, Option<&str>, Option<&str>)) {
    let taken = STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let st = guard.as_mut()?;
        let chain_path = st.chain.loaded_path().map(|p| p.to_string_lossy().into_owned());
        let chain_err = st.chain.last_error().map(str::to_string);
        Some((st.sim_rpc.take()?, std::mem::take(&mut st.cls_cache), chain_path, chain_err))
    });
    let Some((mut rpc, mut cache, chain_path, chain_err)) = taken else { return };
    drain(&mut rpc, &mut cache, chain_path.as_deref(), chain_err.as_deref());
    let back = STATE.with(|cell| match cell.borrow_mut().as_mut() {
        Some(st) => {
            st.sim_rpc = Some(rpc);
            st.cls_cache = cache;
            None
        }
        None => Some(rpc),
    });
    if let Some(mut orphan) = back {
        orphan.shutdown();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn livemods_command_v2(pc: usize, text: *const u8) -> bool {
    STATE.with(|cell| {
        cell.borrow()
            .as_ref()
            .is_some_and(|st| st.chain.command(pc, text))
    })
}

/// arkfix taps (damage, death, the removal witness) reach the chained livemods, as on a live map.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn livemods_tap_v1(kind: u32, regs: *const ark_server_abi::abi::Regs) {
    ark_server_abi::dso_chain::tap(kind, regs);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn livemods_deactivate_v1() {
    STATE.with(|cell| {
        if let Some(mut st) = cell.borrow_mut().take() {
            if let Some(ref mut rpc) = st.sim_rpc {
                rpc.shutdown();
            }
            st.chain.deactivate();
        }
    });
}

fn handle_rcon_exec(st: &mut HarnessState, game_mode: usize) {
    let req_path = st.dir.join(RCON_EXEC_REQ);
    let Ok(raw) = std::fs::read_to_string(&req_path) else { return };
    let _ = std::fs::remove_file(&req_path);
    let id = json_get_str(&raw, "id").unwrap_or_default();
    let cmd = json_get_str(&raw, "cmd").unwrap_or_default();
    let t0 = Instant::now();
    let output = exec_command(&mut st.cls_cache, &cmd, game_mode);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let res = format!(
        "{{\"id\":\"{}\",\"ms\":{:.2},\"output\":\"{}\"}}\n",
        json_escape(&id),
        ms,
        json_escape(&output)
    );
    atomic_write_logged("modharness", &st.dir.join(RCON_EXEC_RES), &res);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;

    /// A sim call that re-enters `livemods_command_v2` (what `ServerGlobalCommand` does through
    /// arkfix) answers instead of aborting the server on a double borrow (Dec 14 core dump).
    #[test]
    fn a_sim_call_that_reenters_livemods_command_answers() {
        let dir = std::env::temp_dir().join(format!("modharness-reenter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        STATE.with(|cell| *cell.borrow_mut() = Some(HarnessState::new(dir.clone())));
        let sock = dir.join(sim_rpc::SIM_SOCK);
        let client = std::thread::spawn(move || {
            let mut stream = UnixStream::connect(&sock).unwrap();
            writeln!(stream, r#"{{"jsonrpc":"2.0","id":1,"method":"exec","params":{{"cmd":"x"}}}}"#).unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            line
        });
        for _ in 0..400 {
            drain_sim_released(|rpc, _, _, _| {
                rpc.drain_tick_with(0.0, |_, _, _| {
                    let handled = unsafe { livemods_command_v2(0, b"x\0".as_ptr()) };
                    Ok(serde_json::json!({ "reentered": true, "handled": handled }))
                })
            });
            if client.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let reply: serde_json::Value = serde_json::from_str(&client.join().unwrap()).unwrap();
        assert_eq!(reply["result"]["reentered"], true);
        unsafe { livemods_deactivate_v1() };
        let _ = std::fs::remove_dir_all(&dir);
    }
}
