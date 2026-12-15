//! Opt-in diagnostics ingest (`POST /api/diag-report`) and the server's own crash/restart reports.
//!
//! Clients (`installer/src/diagnostics`) send `ark_contracts::diag_report::DiagReport` JSON with
//! no auth secret, so the route defends itself: 256 KiB body cap, strict schema (unknown fields
//! rejected), scrubbed again here, 240 reports/hour per address, 256 MiB per day on disk, files
//! older than 30 days pruned. Storage is append-only JSON lines, one file per UTC day:
//! `<ark_dir>/diag-reports/YYYY-MM-DD.jsonl`, each line `{"received_at":<unix>,"report":{..}}`.
//! The sender's address is used for the rate limit only and never stored.
//!
//! Servers report the same way without HTTP: the status poller calls [`note_map_states`], and a
//! map that leaves `online` with no panel job or stop request behind it becomes a
//! `server_restart` report (`detail` = `crash` when the log tail shows a crash line).
//! Read with `ark diag-reports [--since 24h|7d|<unix>] [--install <id>] [--crash] [--limit N] [--json]`
//! (`openark diag-reports` runs it over SSH).
use crate::auth::client_ip;
use crate::config::Config;
use crate::state::{Shared, err};
use crate::util;
use ark_contracts::diag_report::{DiagEvent, DiagReport, MAX_REPORT_BYTES, SCHEMA, scrub::Scrubber};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 60 routine reports/h + urgent bursts (and multiple players behind one NAT IP).
pub const PER_IP_PER_HOUR: u32 = 240;
/// Sized from real 1 h Tiny sessions (~0.3-0.8 MiB/h per active player).
pub const MAX_DAY_BYTES: u64 = 256 << 20;
pub const KEEP_DAYS: i64 = 30;

static RATE: Mutex<Option<HashMap<IpAddr, (u32, u64)>>> = Mutex::new(None);

pub fn reports_dir(c: &Config) -> PathBuf {
    c.ark_dir.join("diag-reports")
}

fn day_name(unix: u64) -> String {
    let (y, m, d) = util::utc_ymd(unix as i64);
    format!("{y:04}-{m:02}-{d:02}.jsonl")
}

/// True when `ip` may send another report now (fixed one-hour windows).
pub fn allow(ip: IpAddr, now: u64) -> bool {
    let mut guard = RATE.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    if map.len() > 50_000 {
        map.retain(|_, (_, start)| now < *start + 3600);
    }
    let slot = map.entry(ip).or_insert((0, now));
    if now >= slot.1 + 3600 {
        *slot = (0, now);
    }
    slot.0 += 1;
    slot.0 <= PER_IP_PER_HOUR
}

/// Parse, check and scrub one client body. `Err` is the HTTP answer.
pub fn accept(body: &[u8]) -> Result<DiagReport, (StatusCode, String)> {
    if body.len() > MAX_REPORT_BYTES {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, format!("report over {MAX_REPORT_BYTES} bytes")));
    }
    let mut r: DiagReport = serde_json::from_slice(body).map_err(|e| (StatusCode::BAD_REQUEST, format!("bad report: {e}")))?;
    if r.source != "client" {
        return Err((StatusCode::BAD_REQUEST, "only client reports are accepted here".into()));
    }
    r.sanitize(&Scrubber::default());
    r.validate().map_err(|e| (StatusCode::BAD_REQUEST, format!("bad report: {e}")))?;
    Ok(r)
}

/// Append one report to today's file. Fails closed at the daily size cap.
pub fn append(dir: &Path, r: &DiagReport, now: u64) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(day_name(now));
    if !path.exists() {
        prune(dir, now);
    }
    let line = json!({ "received_at": now, "report": r }).to_string();
    let used = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if used + line.len() as u64 + 1 > MAX_DAY_BYTES {
        return Err("daily diagnostics storage is full".into());
    }
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|e| e.to_string())?;
    f.write_all(format!("{line}\n").as_bytes()).map_err(|e| e.to_string())
}

/// Delete day files older than [`KEEP_DAYS`].
fn prune(dir: &Path, now: u64) {
    let oldest = day_name(now.saturating_sub(KEEP_DAYS as u64 * 86_400));
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.ends_with(".jsonl") && name.len() == 16 && name < oldest {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub async fn ingest(State(app): State<Shared>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    let now = util::now_unix();
    if !allow(client_ip(&h), now) {
        return err(StatusCode::TOO_MANY_REQUESTS, "too many reports; try again later");
    }
    let r = match accept(&body) {
        Ok(r) => r,
        Err((code, msg)) => return err(code, msg),
    };
    let dir = reports_dir(&app.cfg());
    match tokio::task::spawn_blocking(move || append(&dir, &r, now)).await {
        Ok(Ok(())) => Json(json!({ "ok": true })).into_response(),
        Ok(Err(e)) => err(StatusCode::INSUFFICIENT_STORAGE, e),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "store failed"),
    }
}

// ---------------------------------------------------------------------------
// Server reports
// ---------------------------------------------------------------------------

/// Stable `dr-` id for this server (from its public host; no secret in it).
fn server_id(c: &Config) -> String {
    format!("dr-{}", &util::hex(&util::sha256(format!("server:{}", c.public_host).as_bytes()))[..16])
}

/// A crash line in the last 64 KiB of the map's server log, if any.
fn crash_line(log: &Path) -> Option<String> {
    let mut f = std::fs::File::open(log).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(64 << 10))).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    String::from_utf8_lossy(&buf).lines().rev().find_map(|l| match crate::wait::stream::canary_event(l) {
        Some(crate::wait::stream::CanaryEvent::Crash(why)) => Some(why),
        _ => None,
    })
}

/// Was this stop asked for (a panel job on the map or cluster, or the stop marker)?
fn requested(c: &Config, map: &str) -> bool {
    let job = crate::server::JOBS.lock().unwrap().iter().any(|j| j.running && (j.map.is_none() || j.map.as_deref() == Some(map)));
    job || crate::gate::store::stop_marker(&c.map_dir(map)).exists()
}

/// Build the report for a map that left `online`. `None` when the stop was requested.
pub fn restart_report(c: &Config, map: &str, now_state: &str, crash: Option<String>, was_requested: bool, now: u64) -> Option<DiagReport> {
    if was_requested && crash.is_none() {
        return None;
    }
    let mut e = DiagEvent::new(
        "server_restart",
        now,
        match &crash {
            Some(line) => format!("{map} crashed: {line}"),
            None => format!("{map} left online without a stop request (now {now_state})"),
        },
    );
    e.map = Some(map.to_string());
    e.detail = Some(if crash.is_some() { "crash" } else { "unexpected" }.into());
    let mut r = DiagReport {
        schema: SCHEMA,
        source: "server".into(),
        install_id: server_id(c),
        app_version: env!("CARGO_PKG_VERSION").into(),
        mode: "server".into(),
        sent_at: now,
        events: vec![e],
        ..Default::default()
    };
    r.sanitize(&Scrubber::default());
    Some(r)
}

/// Status-poller hook: compare each map's state with the previous poll.
pub fn note_map_states(c: &Config, prev: &mut HashMap<String, String>, maps: &[Value]) {
    let now = util::now_unix();
    for m in maps {
        let (Some(map), Some(state)) = (m["map"].as_str(), m["state"].as_str()) else { continue };
        let before = prev.insert(map.to_string(), state.to_string());
        if before.as_deref() != Some("online") || state == "online" {
            continue;
        }
        let report = restart_report(c, map, state, crash_line(&c.server_log(map)), requested(c, map), now);
        if let Some(r) = report {
            let _ = append(&reports_dir(c), &r, now);
        }
    }
}

// ---------------------------------------------------------------------------
// Reader: `ark diag-reports`
// ---------------------------------------------------------------------------

/// `24h`, `7d`, `90m` or a unix time.
pub fn parse_since(s: &str, now: u64) -> Result<u64, String> {
    let s = s.trim();
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = n.parse().map_err(|_| format!("bad --since '{s}' (24h, 7d, 90m or unix seconds)"))?;
    let secs = match unit {
        "" => return Ok(n),
        "m" => n * 60,
        "h" => n * 3600,
        "d" => n * 86_400,
        _ => return Err(format!("bad --since '{s}' (24h, 7d, 90m or unix seconds)")),
    };
    Ok(now.saturating_sub(secs))
}

/// Stored lines received at or after `since`, newest first.
pub fn read(dir: &Path, since: u64, crash_only: bool, limit: usize) -> Vec<Value> {
    read_filtered(dir, since, crash_only, None, limit)
}

/// Stored lines received at or after `since`, optionally filtered to one `install_id`, newest first.
pub fn read_filtered(dir: &Path, since: u64, crash_only: bool, install: Option<&str>, limit: usize) -> Vec<Value> {
    let first = day_name(since);
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".jsonl") && n >= first.as_str()))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for f in files.iter().rev() {
        let text = std::fs::read_to_string(f).unwrap_or_default();
        for line in text.lines().rev() {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            if v["received_at"].as_u64().unwrap_or(0) < since {
                continue;
            }
            if let Some(want) = install {
                if v["report"]["install_id"].as_str() != Some(want) {
                    continue;
                }
            }
            if crash_only {
                let Ok(r) = serde_json::from_value::<DiagReport>(v["report"].clone()) else { continue };
                if !r.has_crash() {
                    continue;
                }
            }
            out.push(v);
            if out.len() >= limit {
                return out;
            }
        }
    }
    out
}

pub fn cmd(c: &Config, args: &[&str]) -> Result<(), String> {
    let now = util::now_unix();
    let (mut since, mut crash, mut json_out, mut limit) = (now.saturating_sub(86_400), false, false, 200usize);
    let mut install: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match *a {
            "--since" => since = parse_since(it.next().ok_or("--since needs a value")?, now)?,
            "--install" => install = Some(it.next().ok_or("--install needs a value")?.to_string()),
            "--crash" => crash = true,
            "--json" => json_out = true,
            "--limit" => limit = it.next().and_then(|v| v.parse().ok()).ok_or("--limit needs a number")?,
            other => return Err(format!("unknown argument {other}\nusage: ark diag-reports [--since 24h|7d|<unix>] [--install <id>] [--crash] [--limit N] [--json]")),
        }
    }
    let rows = read_filtered(&reports_dir(c), since, crash, install.as_deref(), limit);
    if json_out {
        println!("{}", Value::Array(rows));
        return Ok(());
    }
    if rows.is_empty() {
        println!("no diagnostics reports since {since}");
    }
    for v in &rows {
        let r = &v["report"];
        println!(
            "{} {} {} {} v{}",
            v["received_at"],
            r["source"].as_str().unwrap_or("?"),
            r["mode"].as_str().unwrap_or("?"),
            r["install_id"].as_str().unwrap_or("?"),
            r["payload_version"].as_u64().map_or("-".to_string(), |p| p.to_string())
        );
        for e in r["events"].as_array().into_iter().flatten() {
            println!("  {:<15} {:<12} {}", e["kind"].as_str().unwrap_or(""), e["map"].as_str().unwrap_or("-"), e["summary"].as_str().unwrap_or(""));
            for f in e["frames"].as_array().into_iter().flatten().take(6) {
                println!("      {}", f.as_str().unwrap_or(""));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
