//! `class-defaults.req` in the map's state dir: writes `class-defaults.txt`, every content class's
//! default-object values that differ from its parent's plus those of the properties the request
//! names (`ark_server_abi::defaults`), which `arkpkg defaults` checks the packages reader against
//! (module 2 step 3 of the native server). Read-only and only when asked, at every mask (a
//! stock-loaded dump comes from a mask-0 testmap); between requests it costs one failed `rename`
//! every 2 s on the game thread. A request already there at boot is answered on the first
//! game-mode tick, before livemods' first pass in the same tick (`game_mode_tick` calls this
//! first), so the dump holds the defaults as the game loaded them. The dump holds the game thread
//! for seconds, so it is refused while any player is connected.
use ark_contracts::class_defaults::{parse_request, CLASS_DEFAULTS_REQ, CLASS_DEFAULTS_TXT};
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::resolve_state_dir;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const CHECK_EVERY: Duration = Duration::from_secs(2);

static START: OnceLock<Instant> = OnceLock::new();
static NEXT_CHECK_MS: AtomicU64 = AtomicU64::new(0);
static STATE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// From `AGameMode::Tick`, on the game thread.
pub fn on_tick() {
    let now_ms = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
    if now_ms < NEXT_CHECK_MS.load(Ordering::Relaxed) {
        return;
    }
    NEXT_CHECK_MS.store(now_ms + CHECK_EVERY.as_millis() as u64, Ordering::Relaxed);
    let dir = match STATE_DIR.get() {
        Some(d) => d,
        None => match resolve_state_dir() {
            Some(d) => STATE_DIR.get_or_init(|| d),
            None => return,
        },
    };
    // Taking the request is the check: the rename succeeds exactly when one is there, and a newer
    // request written meanwhile waits for the next check.
    let (req, taken) = (dir.join(CLASS_DEFAULTS_REQ), dir.join(format!("{CLASS_DEFAULTS_REQ}.taken")));
    if std::fs::rename(&req, &taken).is_err() {
        return;
    }
    let body = std::fs::read_to_string(&taken).unwrap_or_default();
    let _ = std::fs::remove_file(&taken);
    let players = ark_server_abi::world::connected_clients();
    if players > 0 {
        eprintln!("arkfix: class defaults: refused, {players} player(s) connected (the dump holds the game thread for seconds)");
        return;
    }
    let t0 = Instant::now();
    let (text, objects, values) = unsafe { ark_server_abi::defaults::dump_server(&parse_request(&body)) };
    let out = dir.join(CLASS_DEFAULTS_TXT);
    match atomic_write(&out, &text) {
        Ok(()) => eprintln!(
            "arkfix: class defaults: {objects} default objects, {values} values, {:.1} MB in {} ms -> {}",
            text.len() as f64 / 1e6,
            t0.elapsed().as_millis(),
            out.display()
        ),
        Err(e) => eprintln!("arkfix: class defaults: not written: {e}"),
    }
}
