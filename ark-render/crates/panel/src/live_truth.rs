//! Single live-truth API (`GET /api/live-truth`, owner-only) and 5-second background drift watcher.
//!
//! Reads actual running state directly from every map process/receipt, the running panel binary,
//! `/srv/ark/bin/*.so`, `panel.json`, `/srv/ark/client/payload-latest.json`, `/srv/ark/client-status/`,
//! and `/srv/ark/gate/swap-log.jsonl`, compares against the declared `wanted.json`, and broadcasts
//! `"live_truth"` over SSE whenever drift appears or clears.
use crate::auth::owner_only;
use crate::config::Config;
use crate::state::Shared;
use crate::util::{now_unix, read_json_file, read_live_pid, utc_ymd};
use ark_contracts::paths::{ARKFIX_LOADED_JSON, CHILD_PID, LIVE_MODS_JSON, LIVEMODS_LOADED_JSON};
use ark_contracts::sha256::sha256_file;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

const DEFAULT_WANTED_JSON: &str = include_str!("../../../../cluster/wanted.json");
const DRIFT_POLL_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WantedMap {
    pub map: String,
    pub title: String,
    #[serde(default = "default_engine")]
    pub engine: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_engine() -> String {
    "cpp".into()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WantedMod {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub replaced_by: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WantedFeature {
    #[serde(default)]
    pub side: String,
    pub mode: String,
    #[serde(default)]
    pub include_tek: Option<bool>,
    #[serde(default)]
    pub replaces_workshop_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct WantedCompat {
    #[serde(default)]
    pub arkmods_proto: u32,
    #[serde(default)]
    pub loader_abi: u32,
    #[serde(default)]
    pub min_client_payload_version: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WantedPolicy {
    #[serde(default)]
    pub allow_undeclared_workshop_mods: bool,
    #[serde(default = "default_true")]
    pub flag_replaced_workshop_mods: bool,
    #[serde(default = "default_true")]
    pub require_bin_sync: bool,
}

impl Default for WantedPolicy {
    fn default() -> Self {
        Self {
            allow_undeclared_workshop_mods: false,
            flag_replaced_workshop_mods: true,
            require_bin_sync: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WantedState {
    pub schema_version: u32,
    #[serde(default)]
    pub maps: Vec<WantedMap>,
    #[serde(default)]
    pub mods: Vec<WantedMod>,
    #[serde(default)]
    pub features: BTreeMap<String, WantedFeature>,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub compat: WantedCompat,
    #[serde(default)]
    pub policy: WantedPolicy,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DriftItem {
    pub kind: String,
    pub severity: String,
    pub scope: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wanted: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual: Option<String>,
}

pub fn load_wanted(ark_dir: &Path) -> WantedState {
    let on_disk = ark_dir.join("wanted.json");
    if let Ok(raw) = std::fs::read_to_string(&on_disk)
        && let Ok(parsed) = serde_json::from_str::<WantedState>(&raw)
    {
        return parsed;
    }
    serde_json::from_str(DEFAULT_WANTED_JSON).expect("compiled-in cluster/wanted.json must parse")
}

/// Normalizes INI values so `"3"` == `"3.0"` and `"True"` == `"true"` (zero false alarms).
pub fn normalize_setting_value(raw: &str) -> String {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("true") {
        return "true".into();
    }
    if s.eq_ignore_ascii_case("false") {
        return "false".into();
    }
    if let Ok(n) = s.parse::<f64>()
        && n.is_finite()
        && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'+'))
    {
        return if n.fract() == 0.0 {
            format!("{}", n as i64)
        } else {
            format!("{n}")
        };
    }
    s.to_string()
}

fn short_sha(s: Option<&str>) -> String {
    s.map(|v| v.chars().take(12).collect()).unwrap_or_else(|| "-".into())
}

fn sha_opt(path: &Path) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (u64, u128, String)>>> = OnceLock::new();
    let meta = std::fs::metadata(path).ok()?;
    let len = meta.len();
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some((c_len, c_mt, hash)) = guard.get(path)
        && *c_len == len
        && *c_mt == mtime_ns
    {
        return Some(hash.clone());
    }
    let hash = sha256_file(path).ok()?;
    if let Ok(mut guard) = cache.lock() {
        guard.insert(path.to_path_buf(), (len, mtime_ns, hash.clone()));
    }
    Some(hash)
}

fn read_cmdline_mods(pid: u32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let cmd = String::from_utf8_lossy(&raw).replace('\0', " ");
    let after = cmd.split("GameModIds=").nth(1)?;
    let list = after.split(|c: char| c.is_whitespace() || c == '?').next()?;
    let mods: Vec<String> = list
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    (!mods.is_empty()).then_some(mods)
}

fn read_ini_active_mods(c: &Config) -> Option<String> {
    let gus = c.server_dir().join("ShooterGame/Saved/Config/LinuxServer/GameUserSettings.ini");
    let raw = std::fs::read_to_string(gus).ok()?;
    raw.lines()
        .find(|l| l.trim_start().starts_with("ActiveMods="))
        .map(|l| l.trim().to_string())
}

fn read_swap_log_tail(c: &Config, max: usize) -> Vec<Value> {
    let path = c.gate_dir().join("swap-log.jsonl");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let lines: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(max);
    lines[start..]
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

fn read_client_reports(c: &Config) -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(c.client_status_dir()) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("json")
                && let Some(v) = read_json_file(&p)
            {
                out.push(v);
            }
        }
    }
    out
}

fn iso_now() -> String {
    let s = now_unix() as i64;
    let rem = s.rem_euclid(86_400);
    let (y, m, d) = utc_ymd(s);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub fn collect_snapshot(c: &Config) -> Value {
    let t0 = Instant::now();
    let wanted = load_wanted(&c.ark_dir);
    let mut maps_out = Vec::new();
    for m in c.cluster_maps() {
        let dir = c.map_dir(&m.map);
        let pid = read_live_pid(&dir.join(CHILD_PID));
        let running = pid.is_some();
        let af = read_json_file(&dir.join(ARKFIX_LOADED_JSON)).unwrap_or(Value::Null);
        let lm = read_json_file(&dir.join(LIVEMODS_LOADED_JSON)).unwrap_or(Value::Null);
        let mods = read_json_file(&dir.join(LIVE_MODS_JSON)).unwrap_or(Value::Null);
        let ae = read_json_file(&dir.join("auto-engrams.json"));
        let tel = read_json_file(&dir.join("telemetry-latest.json"));
        let cmdline_mods = pid.and_then(read_cmdline_mods);
        let mounted_mods: Vec<String> = mods["mods"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let players: Vec<Value> = mods["players"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|p| {
                        json!({
                            "name": p["name"].as_str().unwrap_or(""),
                            "map": m.map,
                            "payload_version": p["payload_version"].as_u64(),
                            "payload_sha256": p["payload_sha256"].as_str(),
                            "status": p["status"].as_str(),
                            "client_dir": p["client_dir"].as_str(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let auto_engrams = ae.map(|v| {
            json!({
                "mode": v["mode"].as_str().unwrap_or("off"),
                "include_tek": v["include_tek"].as_bool().unwrap_or(false),
                "workshop_mod_active": v["workshop_mod_active"].as_bool().unwrap_or(false),
                "catalog_entries": v["catalog_entries"].as_u64(),
            })
        });
        maps_out.push(json!({
            "map": m.map,
            "title": m.title,
            "running": running,
            "pid": pid,
            "arkfix": {
                "sha256": af["sha256"].as_str(),
                "gen": af["gen"].as_u64(),
                "ok": af["ok"].as_bool().unwrap_or(false),
                "hot_swap": af["hot_swap"].as_bool().unwrap_or(false),
                "swap_ms": af["swap_ms"].as_f64(),
            },
            "livemods": {
                "sha256": lm["sha256"].as_str(),
                "gen": lm["gen"].as_u64(),
                "ok": lm["ok"].as_bool().unwrap_or(false),
            },
            "disk_arkfix_sha256": sha_opt(&dir.join("libarkfix.so")),
            "disk_livemods_sha256": sha_opt(&dir.join("liblivemods.so")),
            "good_arkfix_sha256": sha_opt(&c.gate_dir().join("good").join(&m.map).join("libarkfix.so")),
            "good_livemods_sha256": sha_opt(&c.gate_dir().join("good").join(&m.map).join("liblivemods.so")),
            "pending_change": dir.join("pending-change.json").is_file(),
            "crash_breaker": c.gate_dir().join("blocked").join(format!("breaker-{}.json", m.map)).is_file(),
            "mounted_mods": mounted_mods,
            "cmdline_mods": cmdline_mods,
            "players": players,
            "auto_engrams": auto_engrams,
            "tick_hz": tel.as_ref().and_then(|t| t["tick"]["tick_hz"].as_f64()),
            "p99_ms": tel.as_ref().and_then(|t| t["tick"]["p99_ms"].as_f64()),
        }));
    }

    let rel_cur = read_json_file(&c.ark_dir.join("releases/current.json"));
    let payload_latest = read_json_file(&c.client_payload_latest());
    let active_sweep = read_json_file(&c.gate_dir().join("sweep-state.json"));
    let running_exe_sha = std::env::current_exe().ok().and_then(|p| sha_opt(&p));
    let bin_dir = c.ark_dir.join("bin");
    let panel = json!({
        "running": true,
        "running_exe_sha256": running_exe_sha,
        "bin_sha256": sha_opt(&bin_dir.join("ark")),
        "releases_current_sha": rel_cur.as_ref().and_then(|v| v["sha"].as_str()),
        "releases_current_sha256": rel_cur.as_ref().and_then(|v| v["sha256"].as_str()),
        "bin_arkfix_sha256": sha_opt(&bin_dir.join("libarkfix.so")),
        "bin_livemods_sha256": sha_opt(&bin_dir.join("liblivemods.so")),
        "staging_arkfix_sha256": sha_opt(&c.gate_dir().join("staging/libarkfix.so")),
        "staging_livemods_sha256": sha_opt(&c.gate_dir().join("staging/liblivemods.so")),
        "ini_active_mods_raw": read_ini_active_mods(c),
    });

    let client_feed = json!({
        "version": payload_latest.as_ref().and_then(|v| v["version"].as_u64()),
        "sha256": payload_latest.as_ref().and_then(|v| v["sha256"].as_str()),
        "note": payload_latest.as_ref().and_then(|v| v["note"].as_str()),
        "built_at": payload_latest.as_ref().and_then(|v| v["built_at"].as_u64()),
    });

    let client_reports = read_client_reports(c);
    let recent_swaps = read_swap_log_tail(c, 15);
    let mut snap = json!({
        "captured_at": iso_now(),
        "source": "panel-api",
        "capture_ms": t0.elapsed().as_millis() as u64,
        "maps": maps_out,
        "panel": panel,
        "settings": c.settings,
        "engram_hiding": {
            "hide_vanilla_reusable_engrams": c.hide_vanilla_reusable_engrams,
            "hide_vanilla_splus_engrams": c.hide_vanilla_splus_engrams,
        },
        "client_feed": client_feed,
        "client_reports": client_reports,
        "recent_swaps": recent_swaps,
        "active_sweep": active_sweep,
        "wanted": wanted,
    });

    let drifts = compute_drift_items(&wanted, &snap);
    snap.as_object_mut()
        .unwrap()
        .insert("drifts".into(), serde_json::to_value(&drifts).unwrap_or_else(|_| json!([])));
    snap
}

/// Pure drift detector matching `tools/live-truth.ts` semantics (zero false alarms on clean state).
pub fn compute_drift_items(wanted: &WantedState, snap: &Value) -> Vec<DriftItem> {
    let mut drifts = Vec::new();
    let maps = snap["maps"].as_array().cloned().unwrap_or_default();
    let mut live_by_map: HashMap<String, &Value> = HashMap::new();
    for m in &maps {
        if let Some(id) = m["map"].as_str() {
            live_by_map.insert(id.to_string(), m);
        }
    }
    let wanted_maps: HashMap<&str, &WantedMap> = wanted
        .maps
        .iter()
        .filter(|m| m.enabled)
        .map(|m| (m.map.as_str(), m))
        .collect();

    for (map_id, wm) in &wanted_maps {
        match live_by_map.get(*map_id) {
            Some(lm) if lm["running"].as_bool() == Some(true) => {}
            other => drifts.push(DriftItem {
                kind: "map_offline".into(),
                severity: "error".into(),
                scope: (*map_id).into(),
                summary: format!("{} ({map_id}) is not running", wm.title),
                wanted: Some("running".into()),
                actual: Some(if other.is_some() { "stopped" } else { "missing" }.into()),
            }),
        }
    }
    for (map_id, lm) in &live_by_map {
        if !wanted_maps.contains_key(map_id.as_str()) && lm["running"].as_bool() == Some(true) {
            drifts.push(DriftItem {
                kind: "undeclared_map".into(),
                severity: "warn".into(),
                scope: map_id.clone(),
                summary: format!("Running map {map_id} is not declared in cluster/wanted.json"),
                wanted: Some("not declared".into()),
                actual: Some("running".into()),
            });
        }
    }

    let wanted_mods_by_id: HashMap<&str, &WantedMod> = wanted.mods.iter().map(|m| (m.id.as_str(), m)).collect();
    let active_wanted: Vec<&WantedMod> = wanted
        .mods
        .iter()
        .filter(|m| m.status == "active" || m.status == "replacing")
        .collect();
    let feature_replacements: HashMap<&str, (&str, &str)> = wanted
        .features
        .iter()
        .filter_map(|(k, v)| v.replaces_workshop_id.as_deref().map(|id| (id, (k.as_str(), v.mode.as_str()))))
        .collect();

    let running_maps: Vec<&Value> = maps.iter().filter(|m| m["running"].as_bool() == Some(true)).collect();
    for lm in &running_maps {
        let map_id = lm["map"].as_str().unwrap_or("?");
        let mounted: Vec<String> = lm["mounted_mods"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let mounted_set: BTreeSet<&str> = mounted.iter().map(String::as_str).collect();

        if !wanted.policy.allow_undeclared_workshop_mods {
            for id in &mounted {
                match wanted_mods_by_id.get(id.as_str()) {
                    None => drifts.push(DriftItem {
                        kind: "unwanted_workshop_mod".into(),
                        severity: "error".into(),
                        scope: map_id.into(),
                        summary: format!(
                            "Unnoticed Workshop mod {id} is mounted on {map_id} but not declared in cluster/wanted.json"
                        ),
                        wanted: Some("not mounted".into()),
                        actual: Some(id.clone()),
                    }),
                    Some(wm) if wm.status == "retired" => drifts.push(DriftItem {
                        kind: "unwanted_workshop_mod".into(),
                        severity: "error".into(),
                        scope: map_id.into(),
                        summary: format!("Retired Workshop mod {id} ({}) is still mounted on {map_id}", wm.name),
                        wanted: Some(wm.replaced_by.clone().unwrap_or_else(|| "removed".into())),
                        actual: Some(id.clone()),
                    }),
                    _ => {}
                }
            }
        }
        if wanted.policy.flag_replaced_workshop_mods {
            for wm in &wanted.mods {
                if wm.status == "replacing" && wm.replaced_by.is_some() && mounted_set.contains(wm.id.as_str()) {
                    let fr = feature_replacements.get(wm.id.as_str());
                    let sev = if fr.is_some_and(|(_, mode)| *mode != "off") { "error" } else { "warn" };
                    drifts.push(DriftItem {
                        kind: "replaced_workshop_mod".into(),
                        severity: sev.into(),
                        scope: map_id.into(),
                        summary: format!(
                            "Workshop mod {} ({}) is running on {map_id} and marked for replacement by {}",
                            wm.id,
                            wm.name,
                            wm.replaced_by.as_deref().unwrap_or("openark")
                        ),
                        wanted: Some(format!(
                            "{} ({})",
                            wm.replaced_by.as_deref().unwrap_or("openark"),
                            fr.map_or("on", |(_, m)| *m)
                        )),
                        actual: Some(format!("workshop:{}", wm.id)),
                    });
                }
            }
        }
        for wm in &active_wanted {
            if !mounted_set.contains(wm.id.as_str()) {
                drifts.push(DriftItem {
                    kind: "missing_mod".into(),
                    severity: "error".into(),
                    scope: map_id.into(),
                    summary: format!("Declared mod {} ({}) is missing from running {map_id}", wm.id, wm.name),
                    wanted: Some(wm.id.clone()),
                    actual: Some("not mounted".into()),
                });
            }
        }
        if lm["crash_breaker"].as_bool() == Some(true) {
            drifts.push(DriftItem {
                kind: "rollback_or_breaker".into(),
                severity: "error".into(),
                scope: map_id.into(),
                summary: format!("{map_id} has crash circuit-breaker tripped"),
                wanted: None,
                actual: None,
            });
        }
    }

    let arkfix_shas: BTreeSet<String> = running_maps
        .iter()
        .filter_map(|m| m["arkfix"]["sha256"].as_str().map(|s| short_sha(Some(s))))
        .collect();
    let livemods_shas: BTreeSet<String> = running_maps
        .iter()
        .filter_map(|m| m["livemods"]["sha256"].as_str().map(|s| short_sha(Some(s))))
        .collect();
    if arkfix_shas.len() > 1 {
        let joined: Vec<&str> = arkfix_shas.iter().map(String::as_str).collect();
        drifts.push(DriftItem {
            kind: "map_build_skew".into(),
            severity: "error".into(),
            scope: "cluster".into(),
            summary: format!("Running maps disagree on libarkfix.so: {}", joined.join(" vs ")),
            wanted: Some("one version across all maps".into()),
            actual: Some(joined.join(", ")),
        });
    }
    if livemods_shas.len() > 1 {
        let joined: Vec<&str> = livemods_shas.iter().map(String::as_str).collect();
        drifts.push(DriftItem {
            kind: "map_build_skew".into(),
            severity: "error".into(),
            scope: "cluster".into(),
            summary: format!("Running maps disagree on liblivemods.so: {}", joined.join(" vs ")),
            wanted: Some("one version across all maps".into()),
            actual: Some(joined.join(", ")),
        });
    }

    if wanted.policy.require_bin_sync {
        let bin_af = short_sha(snap["panel"]["bin_arkfix_sha256"].as_str());
        let bin_lm = short_sha(snap["panel"]["bin_livemods_sha256"].as_str());
        if let Some(live_af) = arkfix_shas.iter().next()
            && bin_af != "-"
            && bin_af != *live_af
        {
            drifts.push(DriftItem {
                kind: "bin_build_drift".into(),
                severity: "warn".into(),
                scope: "/srv/ark/bin".into(),
                summary: format!("/srv/ark/bin/libarkfix.so ({bin_af}) disagrees with running maps ({live_af})"),
                wanted: Some(live_af.clone()),
                actual: Some(bin_af),
            });
        }
        if let Some(live_lm) = livemods_shas.iter().next()
            && bin_lm != "-"
            && bin_lm != *live_lm
        {
            drifts.push(DriftItem {
                kind: "bin_build_drift".into(),
                severity: "warn".into(),
                scope: "/srv/ark/bin".into(),
                summary: format!("/srv/ark/bin/liblivemods.so ({bin_lm}) disagrees with running maps ({live_lm})"),
                wanted: Some(live_lm.clone()),
                actual: Some(bin_lm),
            });
        }
    }

    let run_panel = short_sha(snap["panel"]["running_exe_sha256"].as_str());
    let rec_panel = short_sha(snap["panel"]["releases_current_sha256"].as_str());
    if run_panel != "-" && rec_panel != "-" && run_panel != rec_panel {
        drifts.push(DriftItem {
            kind: "panel_metadata_drift".into(),
            severity: "warn".into(),
            scope: "panel".into(),
            summary: format!(
                "/srv/ark/releases/current.json claims panel {} ({rec_panel}) but running panel is {run_panel}",
                snap["panel"]["releases_current_sha"].as_str().unwrap_or("?")
            ),
            wanted: Some(run_panel),
            actual: Some(rec_panel),
        });
    }

    if let Some(raw_ini) = snap["panel"]["ini_active_mods_raw"].as_str() {
        let val = raw_ini.trim().strip_prefix("ActiveMods=").unwrap_or("").trim();
        if !val.is_empty() && !val.split(',').all(|p| p.trim().bytes().all(|b| b.is_ascii_digit())) {
            drifts.push(DriftItem {
                kind: "ini_corruption".into(),
                severity: "warn".into(),
                scope: "GameUserSettings.ini".into(),
                summary: format!("GameUserSettings.ini has non-numeric ActiveMods line: {raw_ini}"),
                wanted: Some("numeric Workshop IDs".into()),
                actual: Some(raw_ini.into()),
            });
        }
    }

    if let Some(want_ae) = wanted.features.get("auto_engrams") {
        for lm in &running_maps {
            let map_id = lm["map"].as_str().unwrap_or("?");
            if let Some(mode) = lm["auto_engrams"]["mode"].as_str()
                && mode != want_ae.mode
            {
                drifts.push(DriftItem {
                    kind: "feature_mode_drift".into(),
                    severity: "error".into(),
                    scope: map_id.into(),
                    summary: format!("{map_id} auto_engrams mode is '{mode}', wanted '{}'", want_ae.mode),
                    wanted: Some(want_ae.mode.clone()),
                    actual: Some(mode.into()),
                });
            }
        }
    }

    let live_settings = snap["settings"].as_object();
    let mut all_keys: BTreeSet<&str> = wanted.settings.keys().map(String::as_str).collect();
    if let Some(obj) = live_settings {
        for k in obj.keys() {
            all_keys.insert(k.as_str());
        }
    }
    for k in all_keys {
        let w = wanted.settings.get(k).map(String::as_str);
        let a = live_settings.and_then(|o| o.get(k)).and_then(Value::as_str);
        match (w, a) {
            (None, Some(av)) => drifts.push(DriftItem {
                kind: "setting_drift".into(),
                severity: "warn".into(),
                scope: "settings".into(),
                summary: format!("Live setting {k}={av} is not declared in cluster/wanted.json"),
                wanted: Some("(default)".into()),
                actual: Some(av.into()),
            }),
            (Some(wv), None) => drifts.push(DriftItem {
                kind: "setting_drift".into(),
                severity: "error".into(),
                scope: "settings".into(),
                summary: format!("Declared setting {k}={wv} is missing from live cluster settings"),
                wanted: Some(wv.into()),
                actual: Some("(unset)".into()),
            }),
            (Some(wv), Some(av)) if normalize_setting_value(wv) != normalize_setting_value(av) => {
                drifts.push(DriftItem {
                    kind: "setting_drift".into(),
                    severity: "error".into(),
                    scope: "settings".into(),
                    summary: format!("Setting {k} is {av} live, wanted {wv}"),
                    wanted: Some(wv.into()),
                    actual: Some(av.into()),
                });
            }
            _ => {}
        }
    }

    let feed_ver = snap["client_feed"]["version"].as_u64().unwrap_or(0);
    if feed_ver > 0 {
        for lm in &running_maps {
            let map_id = lm["map"].as_str().unwrap_or("?");
            for p in lm["players"].as_array().into_iter().flatten() {
                let name = p["name"].as_str().unwrap_or("?");
                if let Some(pv) = p["payload_version"].as_u64() {
                    if pv < feed_ver {
                        drifts.push(DriftItem {
                            kind: "client_behind_feed".into(),
                            severity: "warn".into(),
                            scope: format!("client:{name}"),
                            summary: format!(
                                "Connected client {name} on {map_id} runs payload v{pv}, behind server feed v{feed_ver}"
                            ),
                            wanted: Some(format!("v{feed_ver}")),
                            actual: Some(format!("v{pv}")),
                        });
                    } else if pv > feed_ver {
                        drifts.push(DriftItem {
                            kind: "client_ahead_of_feed".into(),
                            severity: "warn".into(),
                            scope: format!("client:{name}"),
                            summary: format!(
                                "Connected client {name} on {map_id} runs payload v{pv}, ahead of server feed v{feed_ver}"
                            ),
                            wanted: Some(format!("v{feed_ver}")),
                            actual: Some(format!("v{pv}")),
                        });
                    }
                }
            }
        }
    }

    drifts
}

fn drift_signature(snap: &Value) -> String {
    snap["drifts"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|d| {
                    format!(
                        "{}:{}:{}:{}",
                        d["severity"].as_str().unwrap_or(""),
                        d["kind"].as_str().unwrap_or(""),
                        d["scope"].as_str().unwrap_or(""),
                        d["actual"].as_str().unwrap_or("")
                    )
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .unwrap_or_default()
}

/// Background 5-second drift detector: flags any unasked-for change within seconds over SSE.
pub fn spawn_drift_watcher(app: Shared) {
    tokio::spawn(async move {
        let mut last_sig = String::new();
        loop {
            let c = app.cfg();
            let snap = tokio::task::spawn_blocking(move || collect_snapshot(&c)).await;
            if let Ok(snap) = snap {
                let sig = drift_signature(&snap);
                if !last_sig.is_empty() && sig != last_sig {
                    let count = snap["drifts"].as_array().map_or(0, Vec::len);
                    eprintln!("[live-truth] drift state changed ({count} item(s)); notifying connected owners");
                    let _ = app.events.send("live_truth");
                }
                last_sig = sig;
            }
            tokio::time::sleep(DRIFT_POLL_EVERY).await;
        }
    });
}

/// `GET /api/live-truth` — STRICTLY owner-only (401 signed-out, 403 friend, 200 owner).
pub async fn route_live_truth(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.session(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Err(r) = owner_only(&s) {
        return r;
    }
    let c = app.cfg();
    let snap = tokio::task::spawn_blocking(move || collect_snapshot(&c))
        .await
        .unwrap_or_else(|_| json!({ "error": "snapshot task panicked" }));
    crate::routes::gzip_json(&h, "no-store", &snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Role, Session};
    use crate::config;
    use crate::state::App;
    use axum::http::{HeaderValue, StatusCode, header};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, RwLock};

    fn sample_wanted() -> WantedState {
        serde_json::from_value(json!({
            "schema_version": 1,
            "maps": [{ "map": "TheIsland", "title": "The Island", "engine": "cpp", "enabled": true }],
            "mods": [{ "id": "731604991", "name": "Structures Plus (S+)", "source": "workshop", "status": "active", "replaced_by": null }],
            "features": { "auto_engrams": { "side": "server", "mode": "level", "replaces_workshop_id": "1428596566" } },
            "settings": { "GameUserSettings.ini|ServerSettings|HarvestAmountMultiplier": "3.0", "GameUserSettings.ini|ServerSettings|serverPVE": "True" },
            "compat": { "arkmods_proto": 1, "loader_abi": 1, "min_client_payload_version": 1020 },
            "policy": { "allow_undeclared_workshop_mods": false, "flag_replaced_workshop_mods": true, "require_bin_sync": true }
        }))
        .unwrap()
    }

    fn clean_snap() -> Value {
        json!({
            "maps": [{
                "map": "TheIsland", "title": "The Island", "running": true,
                "arkfix": { "sha256": "aaaaaaaaaaaaaaaa" },
                "livemods": { "sha256": "bbbbbbbbbbbbbbbb" },
                "mounted_mods": ["731604991"],
                "players": [{ "name": "Jon", "payload_version": 1022 }],
                "auto_engrams": { "mode": "level" },
                "crash_breaker": false
            }],
            "panel": {
                "running_exe_sha256": "cccccccccccccccc",
                "releases_current_sha": "abc1234",
                "releases_current_sha256": "cccccccccccccccc",
                "bin_arkfix_sha256": "aaaaaaaaaaaaaaaa",
                "bin_livemods_sha256": "bbbbbbbbbbbbbbbb"
            },
            "settings": {
                "GameUserSettings.ini|ServerSettings|HarvestAmountMultiplier": "3",
                "GameUserSettings.ini|ServerSettings|serverPVE": "true"
            },
            "client_feed": { "version": 1022 }
        })
    }

    fn test_app() -> Shared {
        let dir = std::env::temp_dir().join(format!("ark-live-truth-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg = Config {
            listen: "127.0.0.1:0".into(),
            public_host: "localhost".into(),
            ark_dir: dir.clone(),
            steamcmd: PathBuf::from("/bin/true"),
            cluster_id: "test".into(),
            owner_password: String::new(),
            friend_password: String::new(),
            owner_emails: vec![],
            friend_emails: vec![],
            allow_password_login: Some(false),
            friends_can_use_console: false,
            game: config::Game::new("pw".into(), "admin".into()),
            maps: vec!["TheIsland".into()],
            custom_maps: vec![],
            mods: vec![],
            hide_vanilla_reusable_engrams: true,
            hide_vanilla_splus_engrams: true,
            auto_engrams: None,
            auto_engrams_include_tek: None,
            admins: vec![],
            ark_whitelist_enabled: false,
            ark_whitelist: vec![],
            settings: Default::default(),
            map_settings: Default::default(),
            templates: vec![],
            extra_ini: Default::default(),
        };
        let mut sessions = HashMap::new();
        sessions.insert(
            "friend-tok".into(),
            Session { name: "Friend".into(), email: None, picture: None, role: Role::Friend, since: now_unix() },
        );
        sessions.insert(
            "owner-tok".into(),
            Session { name: "Owner".into(), email: None, picture: None, role: Role::Owner, since: now_unix() },
        );
        Arc::new(App {
            path: dir.join("panel.json"),
            token: "bearer-owner-tok".into(),
            google: None,
            dev_test_user: false,
            pelican: None,
            cfg: RwLock::new(cfg),
            sessions: Mutex::new(sessions),
            oauth_states: Mutex::default(),
            failures: Mutex::default(),
            friends_check_limits: Mutex::default(),
            events: tokio::sync::broadcast::channel(8).0,
            live_maps: RwLock::new(Vec::new()),
            poll_nudge: tokio::sync::Notify::new(),
            shutdown: tokio::sync::watch::channel(false).0,
        })
    }

    #[test]
    fn clean_snapshot_has_zero_false_alarms() {
        let w = sample_wanted();
        let s = clean_snap();
        assert_eq!(compute_drift_items(&w, &s), Vec::<DriftItem>::new());
    }

    #[test]
    fn flags_unnoticed_workshop_mod_setting_drift_and_build_drift() {
        let w = sample_wanted();
        let mut s = clean_snap();
        s["maps"][0]["mounted_mods"] = json!(["731604991", "1428596566"]);
        s["panel"]["bin_livemods_sha256"] = json!("1111111111111111");
        s["settings"]["GameUserSettings.ini|ServerSettings|HarvestAmountMultiplier"] = json!("9.0");
        s["maps"][0]["players"][0]["payload_version"] = json!(1020);
        let d = compute_drift_items(&w, &s);
        assert!(d.iter().any(|x| x.kind == "unwanted_workshop_mod" && x.actual.as_deref() == Some("1428596566")));
        assert!(d.iter().any(|x| x.kind == "bin_build_drift"));
        assert!(d.iter().any(|x| x.kind == "setting_drift"));
        assert!(d.iter().any(|x| x.kind == "client_behind_feed"));
    }

    #[test]
    fn compiled_in_cluster_wanted_json_parses_cleanly() {
        let w: WantedState = serde_json::from_str(DEFAULT_WANTED_JSON).expect("wanted.json valid");
        assert_eq!(w.schema_version, 1);
        assert_eq!(w.maps.len(), 6);
    }

    #[tokio::test]
    async fn route_live_truth_is_strictly_owner_only() {
        let app = test_app();

        // Signed out -> 401
        let r_unauth = route_live_truth(State(app.clone()), HeaderMap::new()).await;
        assert_eq!(r_unauth.status(), StatusCode::UNAUTHORIZED);

        // Friend session -> 403
        let mut h_friend = HeaderMap::new();
        h_friend.insert(header::COOKIE, HeaderValue::from_static("ark_session=friend-tok"));
        let r_friend = route_live_truth(State(app.clone()), h_friend).await;
        assert_eq!(r_friend.status(), StatusCode::FORBIDDEN);

        // Owner session -> 200
        let mut h_owner = HeaderMap::new();
        h_owner.insert(header::COOKIE, HeaderValue::from_static("ark_session=owner-tok"));
        let r_owner = route_live_truth(State(app.clone()), h_owner).await;
        assert_eq!(r_owner.status(), StatusCode::OK);

        // Owner CLI bearer token -> 200
        let mut h_bearer = HeaderMap::new();
        h_bearer.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer bearer-owner-tok"));
        let r_bearer = route_live_truth(State(app), h_bearer).await;
        assert_eq!(r_bearer.status(), StatusCode::OK);
    }
}
