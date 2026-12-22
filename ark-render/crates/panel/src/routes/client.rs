//! Signed client DLL/payload distribution, JonsPatch zip, telemetry/timeline ingest, and analytics routes.
use crate::analytics;
use crate::config::Config;
use crate::pack;
use crate::state::{Shared, err};
use crate::util;
use ark_contracts::paths::LIVE_MODS_JSON;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub fn check_report_token(c: &Config, h: &HeaderMap) -> bool {
    let got = h.get("x-ark-report-token").and_then(|v| v.to_str().ok()).map(str::trim).unwrap_or("");
    !got.is_empty() && got == pack::telemetry_token(c)
}

fn require_report_token(c: &Config, h: &HeaderMap) -> Result<(), Response> {
    if check_report_token(c, h) {
        Ok(())
    } else {
        Err(err(StatusCode::UNAUTHORIZED, "invalid report token"))
    }
}

pub fn client_reports_dir(c: &Config) -> PathBuf {
    c.ark_dir.join("client-reports")
}

fn load_client_players(c: &Config) -> Vec<Value> {
    let mut by_key: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(c.client_status_dir()) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Some(v) = util::read_json_file(&p) else { continue };
            let machine = v["machine"].as_str().unwrap_or("").trim().to_string();
            let player = v["player"].as_str().unwrap_or("").trim().to_string();
            let key = if !player.is_empty() {
                player.to_ascii_lowercase()
            } else if !machine.is_empty() {
                machine.to_ascii_lowercase()
            } else {
                continue;
            };
            by_key.insert(key, v);
        }
    }
    for m in c.cluster_maps() {
        let Some(v) = util::read_json_file(&c.map_dir(&m.map).join(LIVE_MODS_JSON)) else { continue };
        for pl in v["players"].as_array().into_iter().flatten() {
            let name = pl["name"].as_str().unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            let pv = pl["payload_version"].as_u64();
            let key = name.to_ascii_lowercase();
            let entry = by_key.entry(key).or_insert_with(|| {
                json!({
                    "player": name,
                    "machine": "",
                    "loader_version": 1,
                    "payload_version": pv.unwrap_or(0),
                    "event": "online",
                    "detail": "",
                    "updated_at": util::stamp(),
                })
            });
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("player".into(), Value::String(name.to_string()));
                obj.insert("online_map".into(), Value::String(m.title.clone()));
                if let Some(ver) = pv {
                    obj.insert("payload_version".into(), Value::Number(ver.into()));
                }
            }
        }
    }
    let mut out: Vec<Value> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        let oa = a.get("online_map").is_some();
        let ob = b.get("online_map").is_some();
        ob.cmp(&oa).then_with(|| {
            b["updated_at"].as_str().unwrap_or("").cmp(a["updated_at"].as_str().unwrap_or(""))
        })
    });
    out
}

fn store_client_status(dir: &Path, body: &[u8]) -> Result<String, (StatusCode, &'static str)> {
    if body.len() > 16 * 1024 {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "status exceeds 16 KB limit"));
    }
    let mut v: Value = serde_json::from_slice(body).map_err(|_| (StatusCode::BAD_REQUEST, "invalid JSON status"))?;
    let Some(obj) = v.as_object_mut() else {
        return Err((StatusCode::BAD_REQUEST, "status must be a JSON object"));
    };
    let machine = obj.get("machine").and_then(|s| s.as_str()).unwrap_or("").trim().to_string();
    let slug: String = machine
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_'))
        .take(32)
        .collect();
    if slug.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "invalid machine name"));
    }
    let dst = dir.join(format!("{slug}.json"));
    if obj.get("player").and_then(|s| s.as_str()).unwrap_or("").trim().is_empty() {
        if let Some(prev) = util::read_json_file(&dst) {
            if let Some(p) = prev.get("player").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) {
                obj.insert("player".into(), Value::String(p.to_string()));
            }
        }
    }
    obj.insert("updated_at".into(), Value::String(util::stamp()));
    let ev = obj.get("event").and_then(|s| s.as_str()).unwrap_or("").to_string();
    std::fs::create_dir_all(dir).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "could not create status dir"))?;
    let tmp = dir.join(format!("{slug}.json.tmp"));
    let bytes = serde_json::to_vec(&v).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "serialize failed"))?;
    std::fs::write(&tmp, &bytes).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "write failed"))?;
    std::fs::rename(&tmp, &dst).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "rename failed"))?;

    if matches!(ev.as_str(), "rollback" | "refused" | "hotswap") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("events.jsonl")) {
            let _ = f.write_all(&bytes);
            let _ = f.write_all(b"\n");
        }
    }
    Ok(slug)
}

pub fn store_client_report(dir: &Path, body: &[u8]) -> Result<String, (StatusCode, &'static str)> {
    if body.len() > 256 * 1024 {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "report exceeds 256 KB limit"));
    }
    let mut v: Value = serde_json::from_slice(body).map_err(|_| (StatusCode::BAD_REQUEST, "invalid JSON report"))?;
    let Some(obj) = v.as_object_mut() else {
        return Err((StatusCode::BAD_REQUEST, "report must be a JSON object"));
    };
    let sid = obj.get("session_id").and_then(|s| s.as_str()).unwrap_or("").trim().to_string();
    if sid.len() < 4 || sid.len() > 40 || !sid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err((StatusCode::BAD_REQUEST, "invalid session_id"));
    }
    obj.insert("received_at".into(), Value::String(util::stamp()));
    std::fs::create_dir_all(dir).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "could not create report dir"))?;
    let dst = dir.join(format!("{sid}.json"));
    let tmp = dir.join(format!("{sid}.json.tmp"));
    let bytes = serde_json::to_vec(&v).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "serialize failed"))?;
    std::fs::write(&tmp, bytes).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "write failed"))?;
    std::fs::rename(&tmp, &dst).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "rename failed"))?;

    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut files: Vec<(SystemTime, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) != Some("json") {
                    return None;
                }
                Some((e.metadata().ok()?.modified().ok()?, p))
            })
            .collect();
        if files.len() > 100 {
            files.sort_by_key(|(mt, _)| *mt);
            for (_, old) in files.iter().take(files.len() - 100) {
                let _ = std::fs::remove_file(old);
            }
        }
    }
    Ok(sid)
}

pub fn load_recent_client_reports(dir: &Path, limit: usize) -> Vec<Value> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                return None;
            }
            Some((e.metadata().ok()?.modified().ok()?, p))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().take(limit).filter_map(|(_, p)| util::read_json_file(&p)).collect()
}

pub async fn client_payload_latest(State(app): State<Shared>, h: HeaderMap) -> Response {
    let path = app.cfg().client_payload_latest();
    match std::fs::read(&path) {
        Ok(bytes) => crate::routes::gzip_response(&h, "application/json", "no-store", bytes),
        Err(_) => err(StatusCode::NOT_FOUND, "no signed client payload published yet"),
    }
}

pub async fn client_payload_manifest(State(app): State<Shared>, h: HeaderMap, UrlPath(ver): UrlPath<String>) -> Response {
    if ver.is_empty() || ver.len() > 12 || !ver.bytes().all(|b| b.is_ascii_digit()) {
        return err(StatusCode::BAD_REQUEST, "invalid payload version");
    }
    let path = app.cfg().client_payloads_dir().join(format!("v{ver}.json"));
    match std::fs::read(&path) {
        Ok(bytes) => crate::routes::gzip_response(&h, "application/json", "no-store", bytes),
        Err(_) => err(StatusCode::NOT_FOUND, "payload manifest not found"),
    }
}

/// Serves a client DLL, streaming pre-compressed `<path>.gz` bytes verbatim when the caller accepts
/// gzip (0 ms CPU, level-9 compression) and falling back cleanly to raw or on-the-fly gzip.
pub fn serve_dll_with_precompressed_gz(
    h: &HeaderMap,
    raw_path: &Path,
    content_disposition: Option<&'static str>,
    not_found_msg: &'static str,
) -> Response {
    if crate::routes::accepts_gzip(h) {
        let mut gz_os = raw_path.as_os_str().to_os_string();
        gz_os.push(".gz");
        let gz_path = PathBuf::from(gz_os);
        if let Ok(gz_bytes) = std::fs::read(&gz_path)
            && !gz_bytes.is_empty()
        {
            let mut res = (
                [
                    (header::CONTENT_TYPE, "application/octet-stream"),
                    (header::CACHE_CONTROL, "no-store"),
                    (header::CONTENT_ENCODING, "gzip"),
                    (header::VARY, "Accept-Encoding"),
                ],
                gz_bytes,
            )
                .into_response();
            if let Some(cd) = content_disposition {
                res.headers_mut()
                    .insert(header::CONTENT_DISPOSITION, header::HeaderValue::from_static(cd));
            }
            return res;
        }
    }
    match std::fs::read(raw_path) {
        Ok(bytes) => {
            let mut res = crate::routes::gzip_response(h, "application/octet-stream", "no-store", bytes);
            if let Some(cd) = content_disposition {
                res.headers_mut()
                    .insert(header::CONTENT_DISPOSITION, header::HeaderValue::from_static(cd));
            }
            res
        }
        Err(_) => err(StatusCode::NOT_FOUND, not_found_msg),
    }
}

pub async fn client_payload_dll(State(app): State<Shared>, h: HeaderMap, UrlPath(ver): UrlPath<String>) -> Response {
    if ver.is_empty() || ver.len() > 12 || !ver.bytes().all(|b| b.is_ascii_digit()) {
        return err(StatusCode::BAD_REQUEST, "invalid payload version");
    }
    let path = app.cfg().client_payloads_dir().join(format!("v{ver}.dll"));
    serve_dll_with_precompressed_gz(&h, &path, None, "payload DLL not found")
}

pub async fn upload_client_status(State(app): State<Shared>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    let c = app.cfg();
    if let Err(r) = require_report_token(&c, &h) {
        return r;
    }
    match store_client_status(&c.client_status_dir(), &body) {
        Ok(machine) => Json(json!({ "ok": true, "machine": machine })).into_response(),
        Err((code, msg)) => err(code, msg),
    }
}

pub async fn client_info(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let path = c.client_dll();
    let loader_version = util::read_json_file(&c.client_loader_meta())
        .and_then(|v| v["version"].as_u64())
        .unwrap_or(1);
    let payload = util::read_json_file(&c.client_payload_latest()).map(|v| {
        json!({
            "version": v["version"].as_u64().unwrap_or(0),
            "sha256": v["sha256"].as_str().unwrap_or(""),
            "size_mb": (v["size"].as_u64().unwrap_or(0) as f64) / 1048576.0,
            "built_at": v["built_at"].as_u64().unwrap_or(0),
            "note": v["note"].as_str().unwrap_or(""),
        })
    });
    let players = load_client_players(&c);
    match std::fs::read(&path) {
        Ok(bytes) => Json(json!({
            "available": true,
            "loader_version": loader_version,
            "size_mb": (bytes.len() as f64) / 1048576.0,
            "sha256": util::hex(&util::sha256(&bytes)),
            "payload": payload,
            "players": players,
        }))
        .into_response(),
        Err(_) => Json(json!({ "available": false, "payload": payload, "players": players })).into_response(),
    }
}

pub async fn client_dll(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let path = app.cfg().client_dll();
    serve_dll_with_precompressed_gz(
        &h,
        &path,
        Some("attachment; filename=\"d3d11.dll\""),
        "client patch DLL is not uploaded yet",
    )
}

pub async fn client_pack_zip(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.session(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mut c = app.cfg();
    if s.role != crate::auth::Role::Owner {
        c.game.server_password.clear();
    }
    let Ok(dll_bytes) = std::fs::read(c.client_dll()) else {
        return err(StatusCode::NOT_FOUND, "client patch DLL is not uploaded yet");
    };
    let host_hdr = h
        .get("x-forwarded-host")
        .or_else(|| h.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("127.") && !s.starts_with("localhost"))
        .unwrap_or("gameservers.noisemakerjon.com");
    let origin = format!("https://{host_hdr}");
    let zip = pack::build_client_pack_zip(&c, &dll_bytes, &origin);
    (
        [
            (header::CONTENT_TYPE, "application/zip"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"JonsPatch.zip\""),
            (header::CACHE_CONTROL, "no-store"),
        ],
        zip,
    )
        .into_response()
}

pub async fn upload_client_report(State(app): State<Shared>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    let c = app.cfg();
    if let Err(r) = require_report_token(&c, &h) {
        return r;
    }
    match store_client_report(&client_reports_dir(&c), &body) {
        Ok(sid) => Json(json!({ "ok": true, "session_id": sid })).into_response(),
        Err((code, msg)) => err(code, msg),
    }
}

pub async fn upload_client_timeline(State(app): State<Shared>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    let c = app.cfg();
    if let Err(r) = require_report_token(&c, &h) {
        return r;
    }
    match analytics::store_timeline(&c, &body) {
        Ok(sid) => Json(json!({ "ok": true, "session_id": sid })).into_response(),
        Err(msg) => err(StatusCode::BAD_REQUEST, msg),
    }
}

#[derive(Deserialize)]
pub struct AnalyticsQuery {
    days: Option<u32>,
    testmap: Option<String>,
}

pub async fn analytics_view(State(app): State<Shared>, h: HeaderMap, Query(q): Query<AnalyticsQuery>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let testmap = q.testmap.filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    let days = q.days.unwrap_or(30);
    match tokio::task::spawn_blocking(move || analytics::build(&c, days, testmap.as_deref())).await {
        Ok(v) => Json(v).into_response(),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "analytics failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_client_report_validates_session_id_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!("ark-panel-reports-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(store_client_report(&dir, br#"{"session_id":"../evil"}"#).is_err());
        assert!(store_client_report(&dir, br#"{"session_id":"abc"}"#).is_err());
        let ok = store_client_report(
            &dir,
            br#"{"session_id":"67540001-deadbeef","machine":"PLAYER-PC","gpu":"RTX 3070","exit_reason":"clean"}"#,
        );
        assert_eq!(ok.as_deref(), Ok("67540001-deadbeef"));
        let loaded = load_recent_client_reports(&dir, 5);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0]["machine"], "PLAYER-PC");
        assert!(loaded[0]["received_at"].as_str().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn precompressed_dll_gz_is_served_verbatim_with_gzip_headers_and_falls_back_cleanly() {
        let dir = std::env::temp_dir().join(format!("ark-panel-gz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let dll = dir.join("v9.dll");
        let gz = dir.join("v9.dll.gz");
        let raw_bytes = vec![0x5Au8; 4096];
        let pre_gz_sentinel = b"\x1f\x8b\x08\x00PRECOMPRESSED-LEVEL9-SENTINEL".to_vec();
        std::fs::write(&dll, &raw_bytes).unwrap();
        std::fs::write(&gz, &pre_gz_sentinel).unwrap();

        // 1. Accept-Encoding: gzip -> serves pre-compressed .dll.gz bytes verbatim (0 ms CPU).
        let mut h_gz = HeaderMap::new();
        h_gz.insert(header::ACCEPT_ENCODING, header::HeaderValue::from_static("gzip, deflate"));
        let res = serve_dll_with_precompressed_gz(&h_gz, &dll, None, "missing");
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()), Some("gzip"));
        assert_eq!(res.headers().get(header::VARY).and_then(|v| v.to_str().ok()), Some("Accept-Encoding"));
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some("application/octet-stream")
        );
        let body = axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body.as_ref(), pre_gz_sentinel.as_slice());

        // 2. Without Accept-Encoding: gzip -> serves raw .dll bytes with no Content-Encoding.
        let h_plain = HeaderMap::new();
        let res_plain = serve_dll_with_precompressed_gz(&h_plain, &dll, Some("attachment; filename=\"d3d11.dll\""), "missing");
        assert_eq!(res_plain.status(), StatusCode::OK);
        assert!(res_plain.headers().get(header::CONTENT_ENCODING).is_none());
        assert_eq!(res_plain.headers().get(header::VARY).and_then(|v| v.to_str().ok()), Some("Accept-Encoding"));
        assert_eq!(
            res_plain.headers().get(header::CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()),
            Some("attachment; filename=\"d3d11.dll\"")
        );
        let body_plain = axum::body::to_bytes(res_plain.into_body(), usize::MAX).await.unwrap();
        assert_eq!(body_plain.as_ref(), raw_bytes.as_slice());

        // 3. When .dll.gz is absent -> falls back to on-the-fly gzip cleanly.
        std::fs::remove_file(&gz).unwrap();
        let res_fb = serve_dll_with_precompressed_gz(&h_gz, &dll, None, "missing");
        assert_eq!(res_fb.status(), StatusCode::OK);
        assert_eq!(res_fb.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()), Some("gzip"));
        let body_fb = axum::body::to_bytes(res_fb.into_body(), usize::MAX).await.unwrap();
        assert_ne!(body_fb.as_ref(), pre_gz_sentinel.as_slice());
        assert!(body_fb.len() < raw_bytes.len());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
