//! Axum router assembly, SPA shell pages, and sanitized static asset serving (`/icons/`, `/maps-art/`).
pub mod client;
pub mod cluster;
pub mod diag_reports;
pub mod diagnostics;
pub mod pelican;
pub mod settings;

use crate::auth;
use crate::state::{Shared, events_stream};
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::Router;
use flate2::Compression;
use flate2::write::GzEncoder;
use std::io::Write;
use std::path::Path;

pub fn router(app: Shared) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/access", get(page))
        .route("/ark", get(page))
        .route("/server/{id}", get(page))
        .route("/assets/app.js", get(app_js))
        .route("/assets/app.css", get(app_css))
        .route("/icons/{file}", get(serve_icon))
        .route("/maps-art/{file}", get(serve_map_art))
        .route("/auth/google", get(auth::google_start))
        .route("/auth/google/callback", get(auth::google_callback))
        .route("/internal/dynamic-config", get(settings::internal_dynamic_config))
        .route("/api/auth/info", get(auth::auth_info))
        .route("/api/login", post(auth::login))
        .route("/api/logout", post(auth::logout))
        .route("/api/events", get(events_stream))
        .route("/api/status", get(cluster::status))
        .route("/api/map/{map}/dinos", get(cluster::map_dinos))
        .route("/api/map/{map}/atlas.json", get(cluster::map_atlas))
        .route("/api/map/{map}/{what}", post(cluster::map_action))
        .route("/api/cluster/{what}", post(cluster::cluster_action))
        .route("/api/console", post(cluster::console))
        .route("/api/broadcast", post(cluster::broadcast))
        .route("/api/player/{what}", post(cluster::player))
        .route("/api/workshop", post(settings::workshop))
        .route("/api/workshop/search", get(settings::workshop_search))
        .route("/api/mods/status", get(settings::mods_status))
        .route("/api/settings", get(settings::get_settings).put(settings::put_settings))
        .route("/api/access", post(auth::update_access))
        .route("/api/templates", post(settings::save_template))
        .route("/api/templates/{id}/delete", post(settings::delete_template))
        .route("/api/client/info", get(client::client_info))
        .route("/api/client/dll", get(client::client_dll))
        .route("/api/client/pack.zip", get(client::client_pack_zip))
        .route("/api/client/jonspatch.zip", get(client::client_pack_zip))
        .route("/api/client/payload/latest", get(client::client_payload_latest))
        .route("/api/client/payload/v/{ver}/manifest", get(client::client_payload_manifest))
        .route("/api/client/payload/v/{ver}/dll", get(client::client_payload_dll))
        .route("/api/client/status", post(client::upload_client_status))
        .route("/api/client-report", post(client::upload_client_report))
        .route("/api/client-timeline", post(client::upload_client_timeline))
        .route(ark_contracts::diag_report::INGEST_PATH, post(diag_reports::ingest))
        .route("/api/analytics", get(client::analytics_view))
        .route("/api/backups", get(cluster::backups))
        .route("/api/backups/{name}/{what}", post(cluster::backup_action))
        .route("/api/logs", get(diagnostics::logs))
        .route("/api/gate", get(diagnostics::gate_status))
        .route("/api/diagnostics", get(diagnostics::diagnostics))
        .route("/api/telemetry", get(diagnostics::telemetry))
        .route("/api/metrics/catalog", get(diagnostics::metrics_catalog))
        .route("/api/metrics/compare", get(diagnostics::metrics_compare))
        .route("/api/bob", get(diagnostics::bob_ask))
        .route("/api/passwords", post(auth::passwords))
        .route("/api/hub/overview", get(pelican::hub_overview))
        .route("/api/hub/eggs", get(pelican::hub_eggs))
        .route("/api/hub/egg-index", get(pelican::hub_egg_index))
        .route("/api/hub/eggs/import", post(pelican::hub_import_egg))
        .route("/api/hub/servers", post(pelican::hub_create_server))
        .route("/api/hub/servers/{id}", delete(pelican::hub_delete_server))
        .route("/api/hub/servers/{id}/detail", get(pelican::hub_server_detail))
        .route("/api/hub/servers/{id}/power", post(pelican::hub_server_power))
        .route("/api/hub/servers/{id}/command", post(pelican::hub_server_command))
        .route("/api/hub/servers/{id}/websocket", get(pelican::hub_server_ws))
        .route("/api/hub/servers/{id}/variable", put(pelican::hub_server_variable))
        .route("/api/hub/servers/{id}/files", get(pelican::hub_server_files))
        .route("/api/hub/servers/{id}/files/content", get(pelican::hub_server_file_read))
        .route("/api/hub/servers/{id}/files/write", post(pelican::hub_server_file_write))
        .route("/api/hub/servers/{id}/backups", post(pelican::hub_server_backup_create))
        .route("/api/hub/servers/{id}/backups/{backup_uuid}", delete(pelican::hub_server_backup_delete))
        .route("/api/hub/whitelist", get(pelican::hub_whitelist_get))
        .route("/api/hub/whitelist/ark", put(pelican::hub_whitelist_ark_update))
        .route("/api/hub/servers/{id}/whitelist", get(pelican::hub_server_whitelist_get).post(pelican::hub_server_whitelist_post))
        .with_state(app)
}

/// Returns true when the HTTP `Accept-Encoding` header explicitly permits `gzip`.
pub fn accepts_gzip(h: &HeaderMap) -> bool {
    h.get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| {
            s.split(',').any(|part| {
                let mut segs = part.split(';');
                let enc = segs.next().map(str::trim).unwrap_or("");
                if !enc.eq_ignore_ascii_case("gzip") {
                    return false;
                }
                !segs.any(|p| p.trim().eq_ignore_ascii_case("q=0"))
            })
        })
}

/// Compresses `bytes` with gzip when the client accepts it and the payload is >= 1 KiB.
pub fn gzip_response(
    h: &HeaderMap,
    content_type: &'static str,
    cache_control: &'static str,
    bytes: Vec<u8>,
) -> Response {
    if accepts_gzip(h) && bytes.len() >= 1024 {
        let mut enc = GzEncoder::new(Vec::with_capacity(bytes.len() / 2), Compression::fast());
        if enc.write_all(&bytes).is_ok()
            && let Ok(compressed) = enc.finish()
        {
            return (
                [
                    (header::CONTENT_TYPE, content_type),
                    (header::CACHE_CONTROL, cache_control),
                    (header::CONTENT_ENCODING, "gzip"),
                    (header::VARY, "Accept-Encoding"),
                ],
                compressed,
            )
                .into_response();
        }
    }
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, cache_control),
            (header::VARY, "Accept-Encoding"),
        ],
        bytes,
    )
        .into_response()
}

/// Serializes `value` as JSON and serves it gzipped when accepted by the caller.
pub fn gzip_json(h: &HeaderMap, cache_control: &'static str, value: &serde_json::Value) -> Response {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    gzip_response(h, "application/json", cache_control, bytes)
}

async fn page() -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Html(include_str!("../../static/dist/index.html"))).into_response()
}

async fn app_js(h: HeaderMap) -> Response {
    gzip_response(
        &h,
        "application/javascript; charset=utf-8",
        "no-cache",
        include_bytes!("../../static/dist/assets/app.js").to_vec(),
    )
}

async fn app_css(h: HeaderMap) -> Response {
    gzip_response(
        &h,
        "text/css; charset=utf-8",
        "no-cache",
        include_bytes!("../../static/dist/assets/app.css").to_vec(),
    )
}

async fn serve_icon(State(app): State<Shared>, UrlPath(file): UrlPath<String>) -> Response {
    serve_asset_file(&app.cfg().icons_dir(), &file)
}

async fn serve_map_art(State(app): State<Shared>, UrlPath(file): UrlPath<String>) -> Response {
    serve_asset_file(&app.cfg().maps_art_dir(), &file)
}

/// Validates a static asset filename strictly (ASCII alnum, `-`, `_`, `.` only; no `..`; known image/tile extension).
pub fn sanitize_asset_filename(file: &str) -> Option<&'static str> {
    if file.is_empty() || file.len() > 96 || file.contains("..") || file.starts_with('.') {
        return None;
    }
    if !file.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
        return None;
    }
    if file.ends_with(".png") {
        Some("image/png")
    } else if file.ends_with(".jpg") || file.ends_with(".jpeg") {
        Some("image/jpeg")
    } else if file.ends_with(".webp") {
        Some("image/webp")
    } else if file.ends_with(".json") {
        Some("application/json")
    } else {
        None
    }
}

fn serve_asset_file(dir: &Path, file: &str) -> Response {
    let Some(mime) = sanitize_asset_filename(file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = dir.join(file);
    match std::fs::read(&path) {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=604800")],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_filename_sanitizer_rejects_traversal_and_allows_tiles() {
        assert_eq!(sanitize_asset_filename("TheIsland_topdown.webp"), Some("image/webp"));
        assert_eq!(sanitize_asset_filename("tile-0_1.png"), Some("image/png"));
        assert_eq!(sanitize_asset_filename("ragnarok.meta.json"), Some("application/json"));
        assert_eq!(sanitize_asset_filename("../panel.json"), None);
        assert_eq!(sanitize_asset_filename("a..b.png"), None);
        assert_eq!(sanitize_asset_filename(".hidden.png"), None);
        assert_eq!(sanitize_asset_filename("sub/tile.png"), None);
        assert_eq!(sanitize_asset_filename("script.sh"), None);
    }

    #[test]
    fn gzip_negotiation_compresses_only_when_accepted() {
        let mut h = HeaderMap::new();
        assert!(!accepts_gzip(&h));
        h.insert(header::ACCEPT_ENCODING, header::HeaderValue::from_static("br, gzip, deflate"));
        assert!(accepts_gzip(&h));

        let payload = "ark-telemetry-payload-".repeat(120).into_bytes();
        let res = gzip_response(&h, "application/json", "no-store", payload.clone());
        assert_eq!(res.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()), Some("gzip"));
        assert_eq!(res.headers().get(header::VARY).and_then(|v| v.to_str().ok()), Some("Accept-Encoding"));

        let mut h_no = HeaderMap::new();
        h_no.insert(header::ACCEPT_ENCODING, header::HeaderValue::from_static("gzip;q=0"));
        assert!(!accepts_gzip(&h_no));
        let plain = gzip_response(&h_no, "application/json", "no-store", payload);
        assert!(plain.headers().get(header::CONTENT_ENCODING).is_none());
    }
}
