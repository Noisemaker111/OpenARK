//! Bi-directional `C++ <-> Rust` seamless handover protocol, zero-loss `.ark` v9 +
//! `.arkprofile`/`.arktribe` freeze-and-load handoff verifier, and Stage-105 world-parity probe
//! for OpenARK's standalone native Rust ASE dedicated server (`games/evolved/ark-handover`).
//!
//! Modules:
//! - [`gate`]: OpenARK `panel` handover file/control protocol (`standby.req`, `request`, `ready`
//!   JSON + KV, `go`, `abort`, `live`, `error`, `handover.lock`), bi-directional `C++ <-> Rust`
//!   interoperability, and real UDP Steam A2S `OWNINGID` cutover verification.
//! - [`handoff`]: `.ark` v9 warm/delta splitting, `.arkprofile`/`.arktribe` atomic staging,
//!   `ark-save` structural diff + full entity census (actors, dinos, structures, items,
//!   inventories, profiles, tribes), fail-closed rollback coordination, and fault-injection hooks.
//! - [`parity_probe`]: Stage-105 world-parity sampler with a built-in connectionless stand-in
//!   `UnstasisCaster` route walker emitting JSONL compatible with `tools/parity/diff.ts`.
//! - [`node`]: Multi-process native server node implementing active serving + standby gate
//!   warming, socket takeover on identical `(game, query, rcon)` ports, and A2S `OWNINGID` flip.
//! - [`soak`]: Multi-round live `ark-server <-> ark-server` handover soak harness with mid-soak
//!   fault-injection fail-closed rollback proof and full census reporting.

pub mod gate;
pub mod handoff;
pub mod node;
pub mod parity_probe;
pub mod soak;

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Atomically writes `bytes` to `path` via a same-directory temp file + rename.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = path.with_file_name(format!(".{fname}.{}.{seq}.tmp", std::process::id()));
    std::fs::write(&tmp, bytes).map_err(|e| format!("write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("rename {} -> {}: {e}", tmp.display(), path.display()))
}

/// Atomically writes UTF-8 text to `path`.
pub fn atomic_write_str(path: &Path, text: &str) -> Result<(), String> {
    atomic_write_bytes(path, text.as_bytes())
}

/// Deterministic 64-bit FNV-1a content digest for save/profile/tribe integrity checks.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Current process resident set size (MiB) sampled from OS counters (`/proc/self/statm` on Linux).
pub fn current_rss_mib() -> f64 {
    ark_world::process_memory()
        .map(|m| m.rss_mib())
        .unwrap_or(0.0)
}

/// Current UNIX wall-clock timestamp in milliseconds.
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
