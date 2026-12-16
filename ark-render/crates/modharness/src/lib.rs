//! In-process test & reflection harness for warm Linux testmaps (`rcon-exec.req` and `modtest.req`) watched via inotify.
#![cfg(target_os = "linux")]

mod modtest;
mod rcon;
mod tameprobe;

use ark_contracts::kv::{atomic_write_logged, json_escape, json_get_str, now_unix_s};
use ark_contracts::paths::{
    MODHARNESS_READY, MODTEST_REQ, RCON_EXEC_READY, RCON_EXEC_REQ, RCON_EXEC_RES, TAMEPROBE_REQ,
};
use ark_server_abi::watch::DirWatch;
use rcon::{CachedClass, exec_command};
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
    /// Tameprobe-spawned dino awaiting KO/sampling (0 = none).
    probe_dino: usize,
}

thread_local! {
    static STATE: RefCell<Option<HarnessState>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn livemods_tick_v2(dir: *const c_char, game_mode: usize) {
    if dir.is_null() {
        return;
    }
    let Ok(d) = unsafe { CStr::from_ptr(dir) }.to_str() else {
        return;
    };
    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let st = guard.get_or_insert_with(|| {
            let dir = PathBuf::from(d);
            HarnessState {
                watch: DirWatch::new(&dir),
                dir,
                last_poll: None,
                announced: false,
                reload_seq: 0,
                cls_cache: HashMap::with_capacity(512),
                probe_dino: 0,
            }
        });
        if !st.announced {
            st.announced = true;
            let info = format!(
                "{{\"pid\":{},\"ts\":{},\"version\":\"modharness-1\"}}\n",
                std::process::id(),
                now_unix_s()
            );
            atomic_write_logged("modharness", &st.dir.join(RCON_EXEC_READY), &info);
            atomic_write_logged("modharness", &st.dir.join(MODHARNESS_READY), &info);
            eprintln!("modharness: ready in {} (pid {})", st.dir.display(), std::process::id());
        }
        let now = Instant::now();
        if st.watch.needs_polling()
            && st
                .last_poll
                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(50))
        {
            return;
        }
        if !st.watch.needs_polling()
            && st
                .last_poll
                .is_some_and(|t| now.duration_since(t) < Duration::from_millis(20))
        {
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
        if ch.has(TAMEPROBE_REQ) {
            tameprobe::handle(&st.dir, &mut st.probe_dino, game_mode);
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn livemods_command_v2(_pc: usize, _text: *const u8) -> bool {
    false
}

fn handle_rcon_exec(st: &mut HarnessState, game_mode: usize) {
    let req_path = st.dir.join(RCON_EXEC_REQ);
    let Ok(raw) = std::fs::read_to_string(&req_path) else {
        return;
    };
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
