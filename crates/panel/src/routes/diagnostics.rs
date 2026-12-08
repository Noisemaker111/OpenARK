//! Cluster diagnostics, server/audit/gate logs, gate status, runtime receipt reader, and `@bob` encyclopedia query routes.
use crate::bob;
use crate::env;
use crate::gate;
use crate::routes::client::{client_reports_dir, load_recent_client_reports};
use crate::server;
use crate::state::Shared;
use crate::util;
use ark_contracts::paths::{ARKFIX_LOADED_JSON, LIVEMODS_LOADED_JSON, SERVER_DIAG_JSONL};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Instant;

pub async fn logs(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let mut server_logs = vec![];
    for m in server::running(&c).await {
        let title = c.map_info(&m).map(|i| i.title).unwrap_or_else(|| m.clone());
        server_logs.push(json!({ "map": title, "lines": server::tail(&c.server_log(&m), 60) }));
    }
    Json(json!({
        "server": server_logs,
        "activity": server::tail(&c.audit_log(), 100),
        "live_changes": gate::read_live_changes(&c.gate_dir(), 100),
    }))
    .into_response()
}

pub async fn gate_status(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    Json(gate::gate_status_json(&app.cfg())).into_response()
}

pub fn read_map_runtime_status(map_dir: &Path, gate_dir: &Path, map: &str) -> Value {
    let arkfix = util::read_json_file(&map_dir.join(ARKFIX_LOADED_JSON));
    let livemods = util::read_json_file(&map_dir.join(LIVEMODS_LOADED_JSON));
    let known_good = gate::load_known_good_manifest(gate_dir, map).map(|m| {
        json!({
            "arkfix_hash": m.arkfix_hash,
            "livemods_hash": m.livemods_hash,
            "captured_at": m.captured_at,
        })
    });
    let pending = gate::read_pending_change(map_dir).map(|p| {
        json!({
            "kind": p.kind,
            "what": p.what,
            "hash": p.hash,
            "ts": p.ts,
            "hot_swapped": p.hot_swapped,
        })
    });
    json!({
        "arkfix": arkfix,
        "livemods": livemods,
        "known_good": known_good,
        "pending": pending,
    })
}

pub async fn diagnostics(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let loadavg = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let (mem_avail_mb, mem_total_mb, swap_used_mb) = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .map(|s| env::parse_meminfo(&s))
        .unwrap_or((None, None, None));
    let mem_total = mem_total_mb.unwrap_or(0);
    let mem_avail = mem_avail_mb.unwrap_or(0);
    let swap_used = swap_used_mb.unwrap_or(0);
    let disk_free_gb = tokio::process::Command::new("df")
        .args(["-BG", "--output=avail", "/"])
        .output()
        .await
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .nth(1)
                .and_then(|l| l.trim().trim_end_matches('G').parse::<u64>().ok())
        });

    let running = server::running(&c).await;
    let mut handles = Vec::new();
    for info in c.cluster_maps() {
        let c2 = c.clone();
        let is_up = running.iter().any(|m| m == &info.map);
        handles.push(tokio::spawn(async move {
            let unit = c2.unit(&info.map);
            let rcon_ms = if is_up {
                let t0 = Instant::now();
                match server::rcon(&c2, &info.map, "ListPlayers").await {
                    Ok(_) => Some(t0.elapsed().as_millis() as u64),
                    Err(_) => None,
                }
            } else {
                None
            };
            let jlog = tokio::process::Command::new("journalctl")
                .args(["-u", &unit, "-n", "25", "--no-pager", "-o", "short-iso"])
                .output()
                .await
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).lines().map(String::from).collect::<Vec<_>>())
                .unwrap_or_default();
            let map_dir = c2.map_dir(&info.map);
            let server_diag = std::fs::read_to_string(map_dir.join(SERVER_DIAG_JSONL))
                .ok()
                .and_then(|raw| raw.lines().rev().find(|l| !l.trim().is_empty()).and_then(|l| serde_json::from_str::<Value>(l).ok()));
            let runtime = read_map_runtime_status(&map_dir, &c2.gate_dir(), &info.map);
            json!({
                "map": info.map,
                "title": info.title,
                "running": is_up,
                "rcon_ms": rcon_ms,
                "tick": server_diag,
                "runtime": runtime,
                "journal": jlog,
            })
        }));
    }
    let mut maps = Vec::new();
    for h in handles {
        if let Ok(v) = h.await {
            maps.push(v);
        }
    }
    let client_reports = load_recent_client_reports(&client_reports_dir(&c), 20);
    Json(json!({
        "host": {
            "loadavg": loadavg,
            "mem_total_mb": mem_total,
            "mem_used_mb": mem_total.saturating_sub(mem_avail),
            "swap_used_mb": swap_used,
            "disk_free_gb": disk_free_gb,
        },
        "maps": maps,
        "client_reports": client_reports,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct BobQuery {
    q: String,
    #[serde(default)]
    map: String,
}

pub async fn bob_ask(State(app): State<Shared>, h: HeaderMap, Query(q): Query<BobQuery>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let map = if q.map.is_empty() {
        c.maps.first().map(String::as_str).unwrap_or("TheIsland")
    } else {
        q.map.as_str()
    };
    let lines = bob::answer(&c, map, &q.q);
    Json(json!({ "map": map, "query": q.q, "lines": lines })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::paths::PENDING_CHANGE_JSON;

    #[test]
    fn read_map_runtime_status_reads_receipts_known_good_and_pending() {
        let root = std::env::temp_dir().join(format!("ark-panel-runtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let map_dir = root.join("maps/TheIsland");
        let gate_dir = root.join("gate");
        let good_dir = gate_dir.join("good/TheIsland");
        std::fs::create_dir_all(&map_dir).unwrap();
        std::fs::create_dir_all(&good_dir).unwrap();

        let empty = read_map_runtime_status(&map_dir, &gate_dir, "TheIsland");
        assert!(empty["arkfix"].is_null());
        assert!(empty["livemods"].is_null());
        assert!(empty["known_good"].is_null());
        assert!(empty["pending"].is_null());

        std::fs::write(
            map_dir.join(ARKFIX_LOADED_JSON),
            r#"{"sha256":"a1b2c3d4e5f60000","gen":3,"pid":4242,"ok":true,"hooks":32,"taps":8,"hot_swap":true,"hot_swapped":true,"swap_ms":36.2,"ticks":900,"at":1796600100}"#,
        )
        .unwrap();
        std::fs::write(
            map_dir.join(LIVEMODS_LOADED_JSON),
            r#"{"sha256":"1122334455667788","gen":2,"pid":4242,"ok":true,"load_ms":145.5,"ticks":900,"at":1796600105}"#,
        )
        .unwrap();
        std::fs::write(
            good_dir.join("manifest.kv"),
            "map=TheIsland\narkfix_hash=a1b2c3d4e5f60000\nlivemods_hash=1122334455667788\ncaptured_at=1796600000\n",
        )
        .unwrap();
        std::fs::write(
            map_dir.join(PENDING_CHANGE_JSON),
            r#"{"ts":1796600100,"kind":"arkfix","what":"promote arkfix","hash":"a1b2c3d4e5f60000","by":"jon","prev_good_dir":"/srv/ark/gate/good/TheIsland","hot_swapped":true}"#,
        )
        .unwrap();

        let st = read_map_runtime_status(&map_dir, &gate_dir, "TheIsland");
        assert_eq!(st["arkfix"]["sha256"], "a1b2c3d4e5f60000");
        assert_eq!(st["arkfix"]["gen"], 3);
        assert_eq!(st["arkfix"]["hot_swap"], true);
        assert_eq!(st["livemods"]["sha256"], "1122334455667788");
        assert_eq!(st["livemods"]["gen"], 2);
        assert_eq!(st["known_good"]["arkfix_hash"], "a1b2c3d4e5f60000");
        assert_eq!(st["known_good"]["livemods_hash"], "1122334455667788");
        assert_eq!(st["pending"]["kind"], "arkfix");
        assert_eq!(st["pending"]["hot_swapped"], true);
        let _ = std::fs::remove_dir_all(&root);
    }
}
