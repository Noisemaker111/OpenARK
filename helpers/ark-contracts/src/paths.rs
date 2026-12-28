//! Typed map-state, staging-gate, and cluster IPC file paths and server environment resolution.
use std::path::{Path, PathBuf};

pub const DEFAULT_GATE_DIR: &str = "/srv/ark/gate";
pub const DEFAULT_MAPS_DIR: &str = "/srv/ark/maps";
pub const DEFAULT_MODS_REL_DIR: &str = "../../Content/Mods";
pub const GLOBAL_PAYLOAD_DIR: &str = "/srv/ark/client";
pub const GLOBAL_PAYLOAD_NAME: &str = "payload-latest.json";
pub const GLOBAL_PAYLOAD_MANIFEST: &str = "/srv/ark/client/payload-latest.json";
pub const SERVER_SYMBOL_MAP: &str = "/srv/ark/ShooterGameServer.map";

// Atomic release directory and filenames.
pub const RELEASES_DIR: &str = "/srv/ark/releases";
pub const RELEASE_BUILD_DIR: &str = "/srv/ark/release-build";
pub const RELEASE_TARGET_DIR: &str = "/srv/ark/release-target";
pub const RELEASE_STATE_JSON: &str = "state.json";
pub const RELEASE_MANIFEST_JSON: &str = "manifest.json";
pub const RELEASE_ROLLBACK_JSON: &str = "rollback.json";
pub const RELEASE_LIVE_JSON: &str = "live.json";
pub const RELEASE_TIMINGS_JSONL: &str = "timings.jsonl";
pub const RELEASE_EVENTS_JSONL: &str = "events.jsonl";

// Shared map-state IPC filenames.
pub const CHILD_PID: &str = "child.pid";
pub const MAP_ATLAS_JSON: &str = "map-atlas.json";
pub const GATE_REFUSAL_JSON: &str = "gate-refusal.json";
pub const ARKFIX_LOADED_JSON: &str = "arkfix-loaded.json";
pub const LIVEMODS_LOADED_JSON: &str = "livemods-loaded.json";
pub const ARKFIX_PING_REQ: &str = "arkfix-ping.req";
pub const ARKFIX_PING_RES: &str = "arkfix-ping.res";
pub const PENDING_CHANGE_JSON: &str = "pending-change.json";
pub const BACKGROUND_SAVE_JSON: &str = "background-save.json";
pub const SERVER_DIAG_JSONL: &str = "server-diag.jsonl";
pub const TICK_CENSUS_REQ: &str = "tick-census.req";
pub const TICK_CENSUS_JSON: &str = "tick-census.json";
pub const TICK_CENSUS_TXT: &str = "tick-census.txt";

pub const LIVE_MODS_TXT: &str = "live-mods.txt";
pub const LIVE_MODS_JSON: &str = "live-mods.json";
pub const LIVE_MOD_RELOAD_REQ: &str = "live-mod-reload.req";
pub const LIVE_MOD_RELOAD_RES: &str = "live-mod-reload.res";
/// One lost thing to load out of a world save (`ark restore`, `livemods/src/restore.rs`).
pub const LIVE_RESTORE_REQ: &str = "live-restore.req";
pub const LIVE_RESTORE_RES: &str = "live-restore.res";
/// Which mod content a running map shows after an in-place reload: `pid=`, then `<mod id>=<content
/// sha256>` and `<mod id>.at_ms=` per reloaded mod. Another `pid` means the map restarted since.
pub const LIVE_MODS_SHOWN_KV: &str = "live-mods-shown.kv";
pub const LIVE_RECONNECT_TXT: &str = "live-reconnect.txt";
pub const LIVE_RECONNECT_DONE: &str = "live-reconnect.done";
pub const LIVE_SETTINGS_KV: &str = "live-settings.kv";
/// `live-settings.kv` key: comma-separated `EngramEntry_*_C` class names hidden live on a
/// running map (the in-memory twin of Game.ini `OverrideNamedEngramEntries=(...,EngramHidden=true)`).
pub const LIVE_HIDDEN_ENGRAMS_KEY: &str = "OpenARKHiddenEngrams";
/// `live-settings.kv` key: `off` | `level` | `all`.
pub const LIVE_AUTO_ENGRAMS_KEY: &str = "OpenARKAutoEngrams";
/// `live-settings.kv` key: comma-separated `EngramEntry_*_C` / item class names (supports `*`).
pub const LIVE_AUTO_ENGRAMS_EXCLUDE_KEY: &str = "OpenARKAutoEngramsExclude";
/// `live-settings.kv` key: `true` | `false` (include Tek/boss engrams in `level` mode).
pub const LIVE_AUTO_ENGRAMS_TEK_KEY: &str = "OpenARKAutoEngramsIncludeTek";
pub const LIVE_AUTO_ENGRAMS_JSON: &str = "auto-engrams.json";

/// A Workshop mod replaced by a built-in OpenARK feature ("always choose ours over theirs").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplacedWorkshopMod {
    pub mod_id: u64,
    pub workshop_name: &'static str,
    pub openark_feature: &'static str,
    /// When true, `check_always_ours` flags any map still running this Workshop mod.
    pub enforced: bool,
}

pub const REPLACED_WORKSHOP_MODS: &[ReplacedWorkshopMod] = &[
    ReplacedWorkshopMod {
        mod_id: 1428596566,
        workshop_name: "Auto Engrams!",
        openark_feature: "OpenARK auto_engrams (OpenARKAutoEngrams=level)",
        enforced: true,
    },
    ReplacedWorkshopMod {
        mod_id: 2863707757,
        workshop_name: "Better Map / ReworkedMinimap",
        openark_feature: "OpenARK built-in minimap/atlas (not yet switched)",
        enforced: false,
    },
];

/// Returns the replacement entry for `mod_id`, if OpenARK ships a replacement for it.
pub fn replaced_workshop_mod(mod_id: u64) -> Option<&'static ReplacedWorkshopMod> {
    REPLACED_WORKSHOP_MODS.iter().find(|r| r.mod_id == mod_id)
}

/// Returns every enforced replaced Workshop mod present in `active_mods`.
pub fn check_always_ours(active_mods: &[u64]) -> Vec<&'static ReplacedWorkshopMod> {
    REPLACED_WORKSHOP_MODS
        .iter()
        .filter(|r| r.enforced && active_mods.contains(&r.mod_id))
        .collect()
}
pub const LIVE_APPLIED_JSON: &str = "live-applied.json";
pub const LIVE_RETRO_JSON: &str = "live-retro.json";
/// What the running game holds for every setting it was given: written a few seconds after an apply and then every 20 s.
pub const LIVE_READBACK_JSON: &str = "live-readback.json";
pub const LIVE_DIAG_REQ: &str = "live-diag.req";
pub const LIVE_DIAG_JSON: &str = "live-diag.json";
pub const DINO_CENSUS_REQ: &str = "dino-census.req";
pub const DINO_CENSUS_JSON: &str = "dino-census.json";
pub const DINO_PROBE_REQ: &str = "dino-probe.req";
pub const DINO_PROBE_TSV: &str = "dino-probe.tsv";
pub const DINO_BPSCAN_REQ: &str = "dino-bpscan.req";
pub const DINO_BPSCAN_TSV: &str = "dino-bpscan.tsv";
pub const DINO_BT_REQ: &str = "dino-bt.req";
pub const DINO_BT_TXT: &str = "dino-bt.txt";
pub const DINO_KO_REQ: &str = "dino-ko.req";
pub const DINO_KO_JSON: &str = "dino-ko.json";
pub const FAST_SPAWNS_MODE: &str = "fast-spawns.mode";
pub const SPAWN_DIAG_REQ: &str = "spawn-diag.req";
pub const SPAWN_DIAG_JSON: &str = "spawn-diag.json";
pub const SPAWN_KILL_TEST_REQ: &str = "spawn-kill-test.req";
pub const SPAWN_KILL_TEST_JSON: &str = "spawn-kill-test.json";
pub const NET_RATE_KV: &str = "net-rate.kv";
pub const NET_RATE_JSONL: &str = "net-rate.jsonl";
pub const WEAPON_SYNC_JSON: &str = "weapon-sync.json";
pub const WEAPON_SYNC_JSONL: &str = "weapon-sync.jsonl";
pub const WEAPON_SYNC_SELFTEST: &str = "weapon-sync.selftest";
pub const WEAPON_SYNC_SELFTEST_RES: &str = "weapon-sync.selftest.res";
pub const HITREG_JSON: &str = "hitreg.json";
pub const HITREG_JSONL: &str = "hitreg.jsonl";
pub const SAMPLER_START: &str = "sampler.start";
pub const SAMPLER_STOP: &str = "sampler.stop";
pub const SAMPLER_TXT: &str = "sampler.txt";
pub const ANALYTICS_PROBE: &str = "analytics-probe";
pub const WANTED_PAYLOAD_TXT: &str = "wanted-payload.txt";
pub const STREAM_ORIGIN_KV: &str = "stream-origin.kv";
pub const STREAM_ORIGIN_JSON: &str = "stream-origin.json";
pub const GLOBAL_STREAM_ORIGIN_KV: &str = "/srv/ark/client/stream-origin.kv";

pub const RCON_EXEC_READY: &str = "rcon-exec.ready";
pub const MODHARNESS_READY: &str = "modharness.ready";
pub const RCON_EXEC_REQ: &str = "rcon-exec.req";
pub const RCON_EXEC_RES: &str = "rcon-exec.res";
pub const MODTEST_REQ: &str = "modtest.req";
pub const MODTEST_RES: &str = "modtest.res";

pub const HANDOVER_READY: &str = "ready";
pub const HANDOVER_GO: &str = "go";
pub const HANDOVER_ABORT: &str = "abort";
pub const HANDOVER_ERROR: &str = "error";

// Gate directory layout builders (shared with crates/panel).
pub fn passes_dir(gate_dir: &Path) -> PathBuf {
    gate_dir.join("passes")
}

pub fn blocked_dir(gate_dir: &Path) -> PathBuf {
    gate_dir.join("blocked")
}

pub fn good_dir(gate_dir: &Path, map: &str) -> PathBuf {
    gate_dir.join("good").join(map)
}

pub fn staging_dir(gate_dir: &Path) -> PathBuf {
    gate_dir.join("staging")
}

pub fn live_changes_log(gate_dir: &Path) -> PathBuf {
    gate_dir.join("live-changes.jsonl")
}

pub fn pass_file(gate_dir: &Path, kind: &str, map: &str, hash: &str) -> PathBuf {
    passes_dir(gate_dir).join(format!("{kind}-{map}-{hash}.pass"))
}

pub fn block_file(gate_dir: &Path, hash: &str) -> PathBuf {
    blocked_dir(gate_dir).join(format!("{hash}.block"))
}

pub fn good_manifest_file(gate_dir: &Path, map: &str) -> PathBuf {
    good_dir(gate_dir, map).join("manifest.kv")
}

// Atomic release layout builders (shared with crates/panel).
pub fn release_dir(releases_dir: &Path, sha: &str) -> PathBuf {
    releases_dir.join(sha)
}

pub fn release_manifest_file(releases_dir: &Path, sha: &str) -> PathBuf {
    release_dir(releases_dir, sha).join(RELEASE_MANIFEST_JSON)
}

pub fn release_state_file(releases_dir: &Path, sha: &str) -> PathBuf {
    release_dir(releases_dir, sha).join(RELEASE_STATE_JSON)
}

pub fn release_rollback_file(releases_dir: &Path, sha: &str) -> PathBuf {
    release_dir(releases_dir, sha).join(RELEASE_ROLLBACK_JSON)
}

pub fn release_live_file(releases_dir: &Path) -> PathBuf {
    releases_dir.join(RELEASE_LIVE_JSON)
}

pub fn release_timings_file(releases_dir: &Path, sha: &str) -> PathBuf {
    release_dir(releases_dir, sha).join(RELEASE_TIMINGS_JSONL)
}

pub fn release_events_file(releases_dir: &Path, sha: &str) -> PathBuf {
    release_dir(releases_dir, sha).join(RELEASE_EVENTS_JSONL)
}

pub fn is_testmap_env() -> bool {
    std::env::var("ARKFIX_TESTMAP")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
}

pub fn is_prod_map(map_dir: Option<&Path>) -> bool {
    if is_testmap_env() {
        return false;
    }
    if std::env::var("ARKFIX_PROD")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    map_dir.is_some_and(|d| {
        let s = d.to_string_lossy();
        s.contains("/maps/") && !s.contains("/testmaps/")
    })
}

pub fn map_name(map_dir: Option<&Path>) -> String {
    if let Ok(m) = std::env::var("ARKFIX_MAP")
        && !m.trim().is_empty()
    {
        return m.trim().to_string();
    }
    map_dir
        .and_then(|d| d.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("unknown")
        .to_string()
}

pub fn gate_dir(map_dir: Option<&Path>) -> PathBuf {
    if let Ok(g) = std::env::var("ARKFIX_GATE_DIR")
        && !g.trim().is_empty()
    {
        return PathBuf::from(g.trim());
    }
    map_dir
        .and_then(|d| d.parent())
        .and_then(|p| p.parent())
        .map(|p| p.join("gate"))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_GATE_DIR))
}

/// Resolves the active map's state directory from `ARKFIX_LIVE_SETTINGS` or `/proc/self/cmdline`.
pub fn resolve_state_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ARKFIX_LIVE_SETTINGS")
        && !p.trim().is_empty()
    {
        return Path::new(p.trim()).parent().map(Path::to_path_buf);
    }
    let raw = std::fs::read("/proc/self/cmdline").ok()?;
    for arg in raw.split(|&b| b == 0) {
        let Ok(s) = std::str::from_utf8(arg) else { continue };
        if let Some(map) = s.strip_prefix("-AltSaveDirectoryName=")
            && !map.is_empty()
            && !map.contains('/')
            && !map.contains("..")
        {
            return Some(PathBuf::from(DEFAULT_MAPS_DIR).join(map));
        }
    }
    None
}

pub fn live_settings_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ARKFIX_LIVE_SETTINGS")
        && !p.trim().is_empty()
    {
        return Some(PathBuf::from(p.trim()));
    }
    resolve_state_dir().map(|d| d.join(LIVE_SETTINGS_KV))
}
