//! `ark env`: sub-second local snapshot of live maps, library hashes, testmaps, Wine maps, and payload version.
use crate::config::Config;
use crate::gate;
use crate::testmap;
use crate::util::{now_unix, read_json_file, read_live_pid};
use crate::wait;
use ark_contracts::paths::{
    ARKFIX_LOADED_JSON, CHILD_PID, LIVEMODS_LOADED_JSON, PENDING_CHANGE_JSON, blocked_dir,
    passes_dir,
};
use ark_contracts::sha256::short_hash;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

fn read_meminfo() -> (Option<u64>, Option<u64>, Option<u64>) {
    let Ok(raw) = std::fs::read_to_string("/proc/meminfo") else {
        return (None, None, None);
    };
    parse_meminfo(&raw)
}

pub fn parse_meminfo(raw: &str) -> (Option<u64>, Option<u64>, Option<u64>) {
    let mut mem_total = None;
    let mut mem_avail = None;
    let mut swap_total = None;
    let mut swap_free = None;
    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(kb) = parts.next().and_then(|v| v.parse::<u64>().ok()) else { continue };
        match key {
            "MemTotal:" => mem_total = Some(kb / 1024),
            "MemAvailable:" => mem_avail = Some(kb / 1024),
            "SwapTotal:" => swap_total = Some(kb / 1024),
            "SwapFree:" => swap_free = Some(kb / 1024),
            _ => {}
        }
    }
    let swap_used = match (swap_total, swap_free) {
        (Some(t), Some(f)) => Some(t.saturating_sub(f)),
        _ => None,
    };
    (mem_avail, mem_total, swap_used)
}

fn find_in_path(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand.display().to_string());
        }
    }
    None
}

fn collect_tools(ark_dir: &Path) -> Value {
    let ark_fallback = ark_dir.join("bin/ark");
    let wine_preferred = ark_dir.join("winclient/wine/bin/wine");
    json!({
        "bun": find_in_path("bun"),
        "cargo": find_in_path("cargo"),
        "watch_run": find_in_path("watch-run"),
        "ark": find_in_path("ark").or_else(|| ark_fallback.is_file().then(|| ark_fallback.display().to_string())),
        "jq": find_in_path("jq"),
        "wine": if wine_preferred.is_file() {
            Some(wine_preferred.display().to_string())
        } else {
            find_in_path("wine")
        },
    })
}

fn is_ignored_wine_dir(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    low == "testmaps" || low == "pgark" || low.ends_with("_sharedassets")
}

fn is_ignored_umap_stem(stem: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "staging", "grid", "perimeter", "obelisks", "masteribl", "landscape",
        "persistent", "riversandlakes", "bossarena", "mainmenu", "shooterentry",
    ];
    let low = stem.to_ascii_lowercase();
    PREFIXES.iter().any(|p| low.starts_with(p))
}

fn strip_map_dir_suffix(name: &str) -> &str {
    for suffix in ["SubMaps", "submaps", "Official", "official"] {
        if let Some(s) = name.strip_suffix(suffix) {
            return s;
        }
    }
    name
}

/// Scans `/srv/ark/winclient/game` using the same rules as `winclient.ts` to list installed Wine maps.
pub fn scan_wine_installed_maps(game_dir: &Path) -> Vec<String> {
    let mut found = BTreeSet::new();
    let roots = [
        (game_dir.join("ShooterGame/Content/Maps"), false),
        (game_dir.join("ShooterGame/Content/Mods"), true),
        (game_dir.join("ShooterGame/SeekFreeContent/Maps"), false),
    ];
    for (root, is_mods) in roots {
        let Ok(rd) = std::fs::read_dir(&root) else { continue };
        for entry in rd.flatten() {
            let sub = entry.path();
            if !sub.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(String::from) else { continue };
            if is_ignored_wine_dir(&name) {
                continue;
            }
            let mut umaps: Vec<String> = std::fs::read_dir(&sub)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| e.path().is_file())
                .filter_map(|e| {
                    let f = e.file_name().to_str()?.to_string();
                    f.to_ascii_lowercase().ends_with(".umap").then_some(f)
                })
                .collect();
            umaps.sort();
            if umaps.is_empty() {
                continue;
            }
            if is_mods && name.bytes().all(|b| b.is_ascii_digit()) && umaps.len() <= 1 {
                continue;
            }
            let base = strip_map_dir_suffix(&name);
            let name_l = name.to_ascii_lowercase();
            let base_l = base.to_ascii_lowercase();
            let mut exact: Option<String> = None;
            let mut cand: Option<String> = None;
            for f in &umaps {
                let stem = &f[..f.len() - 5];
                let sl = stem.to_ascii_lowercase();
                if sl == name_l || sl == format!("{name_l}_p") || sl == base_l || sl == format!("{base_l}_p") {
                    exact = Some(stem.to_string());
                    break;
                }
                if cand.is_none() && !stem.contains('_') && !is_ignored_umap_stem(stem) {
                    cand = Some(stem.to_string());
                }
            }
            found.insert(exact.or(cand).unwrap_or_else(|| base.to_string()));
        }
    }
    found.into_iter().collect()
}

fn collect_warm_clients(ark_dir: &Path) -> Vec<Value> {
    let mut out = Vec::new();
    let warm_root = ark_dir.join("winclient/warm");
    let Ok(rd) = std::fs::read_dir(&warm_root) else { return out };
    let now_s = now_unix();
    let mut entries: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect();
    entries.sort();
    for p in entries {
        let Some(meta) = read_json_file(&p) else { continue };
        let w64 = meta["win64"].as_str().unwrap_or("");
        let st = (!w64.is_empty()).then(|| read_json_file(&Path::new(w64).join("ark-bench-status.json"))).flatten();
        let age = st.as_ref().and_then(|s| s["unix_s"].as_u64()).map(|u| now_s.saturating_sub(u));
        let serving = st.as_ref().is_some_and(|s| s["serving"].as_bool() == Some(true) && age.is_some_and(|a| a <= 20));
        let testmap = meta["testmap"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string());
        out.push(json!({
            "testmap": testmap,
            "unit": meta["unit"].as_str().unwrap_or(""),
            "serving": serving,
            "in_body": st.as_ref().is_some_and(|s| s["in_body"].as_bool() == Some(true)),
            "map": st.as_ref().and_then(|s| s["map"].as_str()),
            "age_s": age,
        }));
    }
    out
}

pub fn build_snapshot(c: &Config) -> Value {
    let (mem_avail, mem_total, swap_used) = read_meminfo();
    let wine_installed = scan_wine_installed_maps(&c.ark_dir.join("winclient/game"));
    let wine_lower: HashSet<String> = wine_installed.iter().map(|m| m.to_ascii_lowercase()).collect();
    let wine_stems: HashSet<String> = wine_lower
        .iter()
        .map(|m| m.strip_suffix("_p").unwrap_or(m).to_string())
        .collect();

    let mut live_maps = Vec::new();
    let mut missing_cluster = Vec::new();
    for info in c.cluster_maps() {
        let mdir = c.map_dir(&info.map);
        let pid = read_live_pid(&mdir.join(CHILD_PID));
        let active = pid.is_some();
        let af = read_json_file(&mdir.join(ARKFIX_LOADED_JSON)).map(|v| {
            json!({
                "sha256": short_hash(v["sha256"].as_str().unwrap_or("")),
                "gen": v["gen"],
                "ok": v["ok"],
                "hot_swap": v["hot_swap"],
                "hot_swapped": v["hot_swapped"],
                "error": v["error"],
            })
        });
        let lm = read_json_file(&mdir.join(LIVEMODS_LOADED_JSON)).map(|v| {
            json!({
                "sha256": short_hash(v["sha256"].as_str().unwrap_or("")),
                "gen": v["gen"],
                "ok": v["ok"],
            })
        });
        let active_log = wait::resolve_active_log_path(&c.server_log(&info.map), pid);
        let save_path = c.map_save_file(&info.map).map(|p| p.display().to_string());
        let ml = info.map.to_ascii_lowercase();
        let ms = ml.strip_suffix("_p").unwrap_or(&ml);
        if !wine_lower.contains(&ml) && !wine_stems.contains(ms) {
            missing_cluster.push(info.map.clone());
        }
        live_maps.push(json!({
            "map": info.map,
            "title": info.title,
            "active": active,
            "pid": pid,
            "active_log": active_log.display().to_string(),
            "save_path": save_path,
            "arkfix": af,
            "livemods": lm,
            "pending_change": mdir.join(PENDING_CHANGE_JSON).is_file(),
            "last_rollback": mdir.join("last-rollback.json").is_file(),
            "crash_breaker": mdir.join("crash-breaker.json").is_file(),
        }));
    }

    let reg = testmap::load_registry(&c.ark_dir);
    let testmaps: Vec<Value> = reg
        .maps
        .values()
        .map(|tm| {
            let pid = read_live_pid(&tm.state_dir.join(CHILD_PID));
            json!({
                "name": tm.name,
                "map": tm.map,
                "owner": tm.owner,
                "unit": tm.unit,
                "game_port": tm.game_port,
                "query_port": tm.query_port,
                "rcon_port": tm.rcon_port,
                "pid": pid,
                "supervised": tm.supervised,
                "prod_gate": tm.prod_gate,
            })
        })
        .collect();

    let payload = read_json_file(&c.client_payload_latest()).map(|v| {
        json!({
            "version": v["version"],
            "sha256": short_hash(v["sha256"].as_str().unwrap_or("")),
            "size": v["size"],
            "note": v["note"],
        })
    });

    let gdir = c.gate_dir();
    let passes_count = std::fs::read_dir(passes_dir(&gdir))
        .map(|rd| rd.flatten().filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("pass")).count())
        .unwrap_or(0);
    let blocked_count = std::fs::read_dir(blocked_dir(&gdir))
        .map(|rd| rd.flatten().filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("block")).count())
        .unwrap_or(0);
    let web_sha = read_json_file(&c.releases_dir().join("current.json"))
        .and_then(|v| v["sha"].as_str().map(String::from));

    json!({
        "host": c.public_host,
        "ark_dir": c.ark_dir.display().to_string(),
        "panel_sha": web_sha,
        "mem_available_mb": mem_avail,
        "mem_total_mb": mem_total,
        "swap_used_mb": swap_used,
        "live_maps": live_maps,
        "testmaps": testmaps,
        "wine_installed_maps": wine_installed,
        "missing_cluster_maps": missing_cluster,
        "warm_clients": collect_warm_clients(&c.ark_dir),
        "payload": payload,
        "tools": collect_tools(&c.ark_dir),
        "gate": {
            "passes": passes_count,
            "blocked": blocked_count,
        },
        "staging": {
            "arkfix": gate::hash_file(&gate::staging_dir(&gdir).join("libarkfix.so")).ok().map(|h| short_hash(&h).to_string()),
            "livemods": gate::hash_file(&gate::staging_dir(&gdir).join("liblivemods.so")).ok().map(|h| short_hash(&h).to_string()),
        },
    })
}

pub fn cmd_env(c: &Config, args: &[&str]) -> Result<(), String> {
    let as_json = args.contains(&"--json");
    let snap = build_snapshot(c);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&snap).unwrap_or_default());
        return Ok(());
    }

    let ram = match (snap["mem_available_mb"].as_u64(), snap["mem_total_mb"].as_u64()) {
        (Some(a), Some(t)) => {
            let sw = snap["swap_used_mb"].as_u64().filter(|&s| s > 0).map(|s| format!(" (swap {s} MiB)")).unwrap_or_default();
            format!("{:.1} / {:.1} GiB free{sw}", a as f64 / 1024.0, t as f64 / 1024.0)
        }
        _ => "unknown".into(),
    };
    println!(
        "ARK env ({}, panel={}): RAM {ram}",
        snap["host"].as_str().unwrap_or(""),
        snap["panel_sha"].as_str().unwrap_or("dev")
    );
    if let Some(pl) = snap["payload"].as_object() {
        println!(
            "  Payload:   v{} ({}{})",
            pl.get("version").and_then(|v| v.as_u64()).unwrap_or(0),
            pl.get("sha256").and_then(|v| v.as_str()).unwrap_or("?"),
            pl.get("note").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).map(|n| format!(" — {n}")).unwrap_or_default()
        );
    }
    let wine_maps: Vec<&str> = snap["wine_installed_maps"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
    let missing: Vec<&str> = snap["missing_cluster_maps"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
    println!(
        "  Wine maps: {}{}",
        if wine_maps.is_empty() { "(none)".into() } else { wine_maps.join(", ") },
        if missing.is_empty() { String::new() } else { format!("  [missing: {}]", missing.join(", ")) }
    );
    println!(
        "  Gate:      {} passes, {} blocked  (staging arkfix={}, livemods={})",
        snap["gate"]["passes"].as_u64().unwrap_or(0),
        snap["gate"]["blocked"].as_u64().unwrap_or(0),
        snap["staging"]["arkfix"].as_str().unwrap_or("none"),
        snap["staging"]["livemods"].as_str().unwrap_or("none"),
    );
    println!("  Live maps:");
    for m in snap["live_maps"].as_array().into_iter().flatten() {
        let name = m["map"].as_str().unwrap_or("");
        let st = if m["active"].as_bool() == Some(true) {
            format!("up(pid={})", m["pid"].as_u64().unwrap_or(0))
        } else {
            "down".into()
        };
        let af = match m["arkfix"].as_object() {
            Some(a) => format!(
                "arkfix={} g{}{}",
                a.get("sha256").and_then(|v| v.as_str()).unwrap_or("?"),
                a.get("gen").and_then(|v| v.as_u64()).unwrap_or(0),
                if a.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                    " FAIL"
                } else if a.get("hot_swapped").and_then(|v| v.as_bool()) == Some(true) {
                    " hot"
                } else if a.get("hot_swap").and_then(|v| v.as_bool()) == Some(true) {
                    " swap-ready"
                } else {
                    ""
                }
            ),
            None => "arkfix=none".into(),
        };
        let lm = match m["livemods"].as_object() {
            Some(l) => format!(
                "livemods={} g{}{}",
                l.get("sha256").and_then(|v| v.as_str()).unwrap_or("?"),
                l.get("gen").and_then(|v| v.as_u64()).unwrap_or(0),
                if l.get("ok").and_then(|v| v.as_bool()) == Some(false) { " FAIL" } else { "" }
            ),
            None => "livemods=none".into(),
        };
        println!("    {name:<14} {st:<15} {af:<32} {lm}");
    }
    let tms = snap["testmaps"].as_array().cloned().unwrap_or_default();
    if !tms.is_empty() {
        let names: Vec<String> = tms
            .iter()
            .map(|t| format!("{}({}, port {})", t["name"].as_str().unwrap_or(""), t["map"].as_str().unwrap_or(""), t["game_port"].as_u64().unwrap_or(0)))
            .collect();
        println!("  Testmaps:  {}", names.join(", "));
    }
    let warms = snap["warm_clients"].as_array().cloned().unwrap_or_default();
    if !warms.is_empty() {
        let ws: Vec<String> = warms
            .iter()
            .map(|w| {
                let status = if w["serving"].as_bool() == Some(true) && w["in_body"].as_bool() == Some(true) {
                    format!("ready {}", w["map"].as_str().unwrap_or(""))
                } else {
                    format!("stale age={}s", w["age_s"].as_u64().unwrap_or(0))
                };
                format!("{}({status})", w["testmap"].as_str().unwrap_or(""))
            })
            .collect();
        println!("  Warm:      {}", ws.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_meminfo_values_in_mib() {
        let raw = "MemTotal:       49152000 kB\nMemAvailable:   24576000 kB\nSwapTotal:       4096000 kB\nSwapFree:        3072000 kB\n";
        assert_eq!(parse_meminfo(raw), (Some(24000), Some(48000), Some(1000)));
    }

    #[test]
    fn scans_wine_maps_and_builds_env_snapshot() {
        let root = std::env::temp_dir().join(format!("ark-env-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let maps_dir = root.join("winclient/game/ShooterGame/Content/Maps");
        std::fs::create_dir_all(maps_dir.join("TheIslandSubMaps")).unwrap();
        std::fs::write(maps_dir.join("TheIslandSubMaps/TheIsland.umap"), b"").unwrap();
        std::fs::create_dir_all(maps_dir.join("TestMaps")).unwrap();
        std::fs::write(maps_dir.join("TestMaps/Ignore.umap"), b"").unwrap();

        let found = scan_wine_installed_maps(&root.join("winclient/game"));
        assert_eq!(found, vec!["TheIsland"]);

        let mut cfg = crate::config::tests::sample_config();
        cfg.ark_dir = root.clone();
        cfg.maps = vec!["TheIsland".into(), "Ragnarok".into()];
        std::fs::create_dir_all(cfg.map_dir("TheIsland")).unwrap();
        std::fs::write(
            cfg.map_dir("TheIsland").join(ARKFIX_LOADED_JSON),
            r#"{"sha256":"abcdef1234567890","gen":4,"ok":true,"hot_swap":true,"hot_swapped":true}"#,
        )
        .unwrap();
        std::fs::create_dir_all(cfg.ark_dir.join("client")).unwrap();
        std::fs::write(cfg.client_payload_latest(), r#"{"version":9,"sha256":"1122334455667788","size":1234,"note":"test"}"#).unwrap();

        let snap = build_snapshot(&cfg);
        assert_eq!(snap["payload"]["version"], 9);
        assert_eq!(snap["payload"]["sha256"], "112233445566");
        assert_eq!(snap["wine_installed_maps"], json!(["TheIsland"]));
        assert_eq!(snap["missing_cluster_maps"], json!(["Ragnarok"]));
        assert_eq!(snap["live_maps"][0]["arkfix"]["sha256"], "abcdef123456");
        assert_eq!(snap["live_maps"][0]["arkfix"]["gen"], 4);
        assert!(snap["tools"].is_object());
        assert!(snap["tools"].get("bun").is_some());
        assert!(snap["tools"].get("watch_run").is_some());
        let _ = std::fs::remove_dir_all(&root);
    }
}
