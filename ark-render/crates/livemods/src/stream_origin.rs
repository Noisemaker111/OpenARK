//! Zero-overhead opt-in ASE thin-client stream-origin auto-discovery in `liblivemods.so`.
//!
//! Enables stock Steam clients and 0.37 GB thin clients to join the EXACT SAME ASE server:
//! - Opt-in via `stream-origin.kv` (per-map or `/srv/ark/client/stream-origin.kv`) or
//!   `ARK_STREAM_ORIGIN_URL` (+ optional `ARK_STREAM_CATALOG_FP`, `ARK_STREAM_CODECS`,
//!   `ARK_STREAM_PREPACKED`). When unconfigured, performs zero Steam KV writes and sends zero RPCs.
//! - Stock Steam clients never send `arkmods hello`, so they receive 0 `stream_origin` RPCs and
//!   silently ignore the optional `ARKSTREAM_s` Steam `A2S_RULES` key.
//! - Thin/DLL clients automatically receive `stream_origin <url>|<fp_hex>|<codecs>|<prepacked>`
//!   on `hello` (and on demand via `arkmods stream_origin?`), and can read `ARKSTREAM_s` pre-join.
//! - 100% hot-swap safe: spawns 0 threads, allocates 0 extra inotify fds, and resets all state
//!   in `deactivate()`.

use ark_contracts::kv::atomic_write_logged;
use ark_contracts::paths::{GLOBAL_STREAM_ORIGIN_KV, STREAM_ORIGIN_JSON, STREAM_ORIGIN_KV};
use ark_contracts::stream_origin::{
    ENV_STREAM_CATALOG_FP, ENV_STREAM_CODECS, ENV_STREAM_ORIGIN_URL, ENV_STREAM_PREPACKED,
    STREAM_ORIGIN_QUERY_CMD, StreamOriginAdvertisement, parse_fingerprint_hex,
};
#[cfg(target_os = "linux")]
use ark_contracts::stream_origin::STEAM_A2S_STREAM_ORIGIN_KEY;
#[cfg(target_os = "linux")]
use ark_server_abi::watch::Changed;
use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::ffi::{CString, c_char, c_void};
use std::hash::Hash;
use std::path::Path;
use std::sync::Mutex;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const SET_KEY_VALUE_SLOT: usize = 0xA0 / 8; // ISteamGameServer012::SetKeyValue slot 20
#[cfg(target_os = "linux")]
const REFRESH_EVERY: Duration = Duration::from_secs(5);

static CURRENT: Mutex<Option<StreamOriginAdvertisement>> = Mutex::new(None);
static LAST_WRITTEN_JSON: Mutex<String> = Mutex::new(String::new());

#[cfg(target_os = "linux")]
thread_local! {
    static LAST_STEAM_REFRESH: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static FORCE_REFRESH_PASSES: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Returns the currently active stream-origin advertisement, if configured.
pub fn current() -> Option<StreamOriginAdvertisement> {
    CURRENT.lock().ok().and_then(|g| g.clone())
}

/// Returns a JSON value fragment for `live-mods.json` (`"null"` when unconfigured).
pub fn status_json_value() -> String {
    match current() {
        Some(adv) => adv.to_json(),
        None => "null".to_string(),
    }
}

/// True if an incoming `ServerGlobalCommand` / `ServerCheat` is a thin-client origin query.
pub fn is_query_command(text: &str) -> bool {
    text.trim().eq_ignore_ascii_case(STREAM_ORIGIN_QUERY_CMD)
}

/// Pure precedence resolver:
/// 1. Per-map `<state_dir>/stream-origin.kv`
/// 2. Global `/srv/ark/client/stream-origin.kv`
/// 3. Process environment (`ARK_STREAM_ORIGIN_URL`, `ARK_STREAM_CATALOG_FP`, `ARK_STREAM_CODECS`, `ARK_STREAM_PREPACKED`)
pub fn resolve_advertisement_from<F>(
    state_dir: &Path,
    global_kv: &Path,
    mut env_get: F,
) -> Option<StreamOriginAdvertisement>
where
    F: FnMut(&str) -> Option<String>,
{
    for path in [state_dir.join(STREAM_ORIGIN_KV), global_kv.to_path_buf()] {
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Some(adv) = StreamOriginAdvertisement::from_kv(&raw) {
                return Some(adv);
            }
        }
    }
    let url = env_get(ENV_STREAM_ORIGIN_URL)?;
    let fp = env_get(ENV_STREAM_CATALOG_FP)
        .and_then(|s| parse_fingerprint_hex(&s))
        .unwrap_or(0);
    let codecs_owned = env_get(ENV_STREAM_CODECS);
    let codecs_refs: Vec<&str> = match codecs_owned.as_deref() {
        Some(csv) => csv.split(',').collect(),
        None => vec!["texwire", "zstd"],
    };
    let prepacked = env_get(ENV_STREAM_PREPACKED)
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    StreamOriginAdvertisement::new(&url, fp, &codecs_refs, prepacked)
}

pub fn resolve_advertisement(state_dir: &Path) -> Option<StreamOriginAdvertisement> {
    resolve_advertisement_from(state_dir, Path::new(GLOBAL_STREAM_ORIGIN_KV), |k| {
        std::env::var(k).ok()
    })
}

/// Pure helper computing which players receive a `stream_origin` handshake command.
/// Stock Steam clients (not in `capable`) are NEVER targeted -> 0 bytes / 0 overhead.
pub fn handshake_cmds_for_players<P: Copy + Eq + Hash>(
    adv: Option<&StreamOriginAdvertisement>,
    connected: &[P],
    capable: &HashSet<P>,
) -> Vec<(P, String)> {
    let Some(adv) = adv else {
        return Vec::new();
    };
    let cmd = adv.encode_wire_cmd();
    connected
        .iter()
        .copied()
        .filter(|p| capable.contains(p))
        .map(|p| (p, cmd.clone()))
        .collect()
}

/// Resets all module state cleanly before a `liblivemods.so` hot-swap (0 leaked fds, 0 leaked threads).
pub fn deactivate() {
    if let Ok(mut g) = CURRENT.lock() {
        *g = None;
    }
    if let Ok(mut g) = LAST_WRITTEN_JSON.lock() {
        g.clear();
    }
    #[cfg(target_os = "linux")]
    {
        LAST_STEAM_REFRESH.with(|c| c.set(None));
        FORCE_REFRESH_PASSES.with(|c| c.set(0));
    }
}

#[cfg(any(target_os = "linux", test))]
fn write_status_file(state_dir: &Path, adv: Option<&StreamOriginAdvertisement>) {
    let body = match adv {
        Some(a) => format!("{{\"enabled\":true,\"origin\":{}}}\n", a.to_json()),
        None => "{\"enabled\":false,\"origin\":null}\n".to_string(),
    };
    if let Ok(mut last) = LAST_WRITTEN_JSON.lock() {
        if *last == body {
            return;
        }
        *last = body.clone();
    }
    atomic_write_logged("livemods", &state_dir.join(STREAM_ORIGIN_JSON), &body);
}

#[cfg(target_os = "linux")]
unsafe fn set_steam_key_value(key: &str, val: &str) -> bool {
    type SteamGameServerFn = unsafe extern "C" fn() -> *mut c_void;
    type SetKeyValueFn = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char);

    let sym = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"SteamGameServer".as_ptr()) };
    if sym.is_null() {
        return false;
    }
    let get_gs: SteamGameServerFn = unsafe { std::mem::transmute(sym) };
    let gs = unsafe { get_gs() };
    if gs.is_null() {
        return false;
    }
    let vt = unsafe { *(gs as *const *const usize) };
    if vt.is_null() {
        return false;
    }
    let fn_ptr = unsafe { *vt.add(SET_KEY_VALUE_SLOT) };
    if fn_ptr == 0 {
        return false;
    }
    let set_kv: SetKeyValueFn = unsafe { std::mem::transmute(fn_ptr) };
    let (Ok(k), Ok(v)) = (CString::new(key), CString::new(val)) else {
        return false;
    };
    unsafe { set_kv(gs, k.as_ptr(), v.as_ptr()) };
    true
}

/// Re-asserts `ARKSTREAM_s` in Steam `A2S_RULES` after `UpdatePublishedSession` / `ClearAllKeyValues`.
#[cfg(target_os = "linux")]
pub fn force_refresh() -> bool {
    let Some(adv) = current() else {
        return false;
    };
    FORCE_REFRESH_PASSES.with(|c| c.set(10));
    let payload = adv.encode_payload();
    let ok = unsafe { set_steam_key_value(STEAM_A2S_STREAM_ORIGIN_KEY, &payload) };
    LAST_STEAM_REFRESH.with(|c| c.set(Some(Instant::now())));
    eprintln!("livemods: force-refreshed {STEAM_A2S_STREAM_ORIGIN_KEY}={payload} (ok={ok})");
    ok
}

/// Pushes `stream_origin` to one capable (thin/DLL) player upon `Reply::Hello` or `arkmods stream_origin?`.
#[cfg(target_os = "linux")]
pub fn sync_player(p: crate::players::Player) -> bool {
    let Some(adv) = current() else {
        return false;
    };
    let cmd = adv.encode_wire_cmd();
    crate::players::send(p, &cmd)
}

/// 100 ms periodic pass (zero work when unconfigured and unchanged). Returns `true` if config changed.
#[cfg(target_os = "linux")]
pub fn tick(
    state_dir: &Path,
    ch: &Changed,
    connected: &[crate::players::Player],
    capable: &HashSet<crate::players::Player>,
) -> bool {
    let file_changed = ch.has(STREAM_ORIGIN_KV);
    let now = Instant::now();
    let forced = FORCE_REFRESH_PASSES.with(|c| {
        let n = c.get();
        if n > 0 {
            c.set(n - 1);
            true
        } else {
            false
        }
    });
    let refresh_due = forced
        || LAST_STEAM_REFRESH.with(|c| c.get().is_none_or(|t| now.duration_since(t) >= REFRESH_EVERY));
    if !file_changed && !refresh_due {
        return false;
    }

    let next = resolve_advertisement(state_dir);
    let changed = {
        let mut g = CURRENT.lock().unwrap();
        let diff = *g != next;
        if diff {
            *g = next.clone();
        }
        diff
    };

    if changed {
        write_status_file(state_dir, next.as_ref());
        if let Some(ref adv) = next {
            eprintln!("livemods: stream-origin active -> {}", adv.encode_payload());
            for (p, cmd) in handshake_cmds_for_players(Some(adv), connected, capable) {
                let _ = crate::players::send(p, &cmd);
            }
        } else {
            eprintln!("livemods: stream-origin cleared");
        }
    }

    if let Some(ref adv) = next {
        if changed || refresh_due {
            let payload = adv.encode_payload();
            let _ = unsafe { set_steam_key_value(STEAM_A2S_STREAM_ORIGIN_KEY, &payload) };
            LAST_STEAM_REFRESH.with(|c| c.set(Some(now)));
        }
    } else if refresh_due {
        LAST_STEAM_REFRESH.with(|c| c.set(Some(now)));
    }

    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stock_steam_client_unaffected_and_thin_client_auto_discovers_origin() {
        let adv = StreamOriginAdvertisement::new(
            "https://ase-origin.noisemakerjon.com",
            0x4c6a_1122_3344_5566,
            &["texwire", "zstd"],
            true,
        )
        .unwrap();

        // Players 10 & 30 are stock Steam clients (never sent `arkmods hello`).
        // Player 20 is a 0.37 GB thin client (`capable` after `arkmods hello`).
        let connected = [10u32, 20u32, 30u32];
        let mut capable = HashSet::new();
        capable.insert(20u32);

        let cmds = handshake_cmds_for_players(Some(&adv), &connected, &capable);
        assert_eq!(cmds.len(), 1, "only capable thin client gets stream_origin");
        assert_eq!(cmds[0].0, 20u32);

        // Thin client parses URL + fingerprint + codecs + prepacked cleanly with zero manual flags
        let parsed = StreamOriginAdvertisement::decode_wire_cmd(&cmds[0].1).unwrap();
        assert_eq!(parsed.url, "https://ase-origin.noisemakerjon.com");
        assert_eq!(parsed.catalog_fingerprint, 0x4c6a_1122_3344_5566);
        assert_eq!(parsed.codecs, vec!["texwire", "zstd"]);
        assert!(parsed.supports_texwire());
        assert!(parsed.prepacked);

        // When opt-in origin is NOT configured -> 0 commands sent to anyone
        assert!(handshake_cmds_for_players(None, &connected, &capable).is_empty());
    }

    #[test]
    fn precedence_per_map_kv_over_global_kv_over_env_and_hotswap_deactivate() {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("livemods-stream-origin-{ns}"));
        let state_dir = base.join("state");
        let global_dir = base.join("client");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::create_dir_all(&global_dir).unwrap();
        let global_kv = global_dir.join(STREAM_ORIGIN_KV);

        // 1. Neither file nor env -> None (opt-in disabled)
        assert_eq!(resolve_advertisement_from(&state_dir, &global_kv, |_| None), None);

        // 2. Env var fallback (`ARK_STREAM_ORIGIN_URL`)
        let env_adv = resolve_advertisement_from(&state_dir, &global_kv, |k| match k {
            ENV_STREAM_ORIGIN_URL => Some("http://147.135.6.166:8792".into()),
            ENV_STREAM_CATALOG_FP => Some("0011223344556677".into()),
            ENV_STREAM_CODECS => Some("texwire,zstd".into()),
            ENV_STREAM_PREPACKED => Some("1".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(env_adv.url, "http://147.135.6.166:8792");
        assert_eq!(env_adv.catalog_fingerprint, 0x0011_2233_4455_6677);
        assert!(env_adv.prepacked);

        // 3. Global KV overrides env
        std::fs::write(
            &global_kv,
            "url=https://global.example.com\nfingerprint=aaaa0000bbbb1111\ncodecs=zstd\nprepacked=0\n",
        )
        .unwrap();
        let g_adv = resolve_advertisement_from(&state_dir, &global_kv, |k| {
            (k == ENV_STREAM_ORIGIN_URL).then(|| "http://147.135.6.166:8792".into())
        })
        .unwrap();
        assert_eq!(g_adv.url, "https://global.example.com");
        assert_eq!(g_adv.codecs, vec!["zstd"]);
        assert!(!g_adv.prepacked);

        // 4. Per-map KV overrides global KV
        std::fs::write(
            state_dir.join(STREAM_ORIGIN_KV),
            "url=http://147.135.6.166:8792\nfingerprint=cafebabe00001111\ncodecs=texwire,zstd\nprepacked=1\n",
        )
        .unwrap();
        let m_adv = resolve_advertisement_from(&state_dir, &global_kv, |_| None).unwrap();
        assert_eq!(m_adv.url, "http://147.135.6.166:8792");
        assert_eq!(m_adv.catalog_fingerprint, 0xcafe_babe_0000_1111);
        assert!(m_adv.prepacked);

        // 5. Status file + hot-swap deactivate leaves clean state across repeated cycles
        write_status_file(&state_dir, Some(&m_adv));
        let status_raw = std::fs::read_to_string(state_dir.join(STREAM_ORIGIN_JSON)).unwrap();
        let j: serde_json::Value = serde_json::from_str(&status_raw).unwrap();
        assert_eq!(j["enabled"], true);
        assert_eq!(j["origin"]["url"], "http://147.135.6.166:8792");

        for _ in 0..5 {
            *CURRENT.lock().unwrap() = Some(m_adv.clone());
            assert!(current().is_some());
            deactivate();
            assert!(current().is_none());
            assert_eq!(status_json_value(), "null");
        }

        assert!(is_query_command("arkmods stream_origin?"));
        assert!(!is_query_command("arkmods hello v18"));

        let _ = std::fs::remove_dir_all(&base);
    }
}
