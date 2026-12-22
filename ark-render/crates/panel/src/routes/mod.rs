//! Axum router assembly, SPA shell pages, and sanitized static asset serving (`/icons/`, `/maps-art/`).
//! Owner actions are `table::` adapters onto `api::COMMANDS` (plus `/api/v1` itself); every other
//! route is listed in `NOT_COMMANDS` with the reason it is not one. `api::tests` enforces both.
pub mod client;
pub mod cluster;
pub mod diag_reports;
pub mod diagnostics;
pub mod friends;
pub mod pelican;
pub mod settings;
pub mod table;

use crate::api;
use crate::auth;
use crate::rent;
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
        .route("/games", get(page))
        .route("/ark", get(page))
        .route("/server/{id}", get(page))
        .route("/assets/app.js", get(app_js))
        .route("/assets/app.css", get(app_css))
        .route("/art/{name}", get(art))
        .route("/icons/{file}", get(serve_icon))
        .route("/maps-art/{file}", get(serve_map_art))
        .route("/auth/google", get(auth::google_start))
        .route("/auth/google/callback", get(auth::google_callback))
        .route("/invite/{token}", get(auth::invite_page).post(auth::invite_accept))
        .route("/internal/dynamic-config", get(settings::internal_dynamic_config))
        .route("/api/auth/info", get(auth::auth_info))
        .route("/api/me", get(auth::me))
        .route("/api/rent", get(rent::overview))
        .route("/api/rent/request", post(rent::request))
        .route("/api/rent/close", post(rent::close))
        .route("/api/rent/test-signup", post(rent::test_signup))
        .route("/api/login", post(auth::login))
        .route("/api/logout", post(auth::logout))
        .route("/api/v1", get(api::http::list))
        .route("/api/v1/{*cmd}", post(api::http::call))
        .route("/api/events", get(events_stream))
        .route("/api/status", get(table::status))
        .route("/api/map/{map}/dinos", get(table::map_dinos))
        .route("/api/map/{map}/atlas.json", get(cluster::map_atlas))
        .route("/api/map/{map}/{what}", post(table::map_action))
        .route("/api/cluster/{what}", post(table::cluster_action))
        .route("/api/console", post(table::console))
        .route("/api/broadcast", post(table::broadcast))
        .route("/api/player/{what}", post(table::player))
        .route("/api/workshop", post(table::workshop))
        .route("/api/workshop/search", get(table::workshop_search))
        .route("/api/mods/status", get(table::mods_status))
        .route("/api/settings", get(table::settings_get).put(table::settings_put))
        .route("/api/settings/history", get(table::settings_history))
        .route("/api/settings/undo", post(table::settings_undo))
        .route("/api/settings/propose", post(table::settings_propose))
        .route("/api/access", post(table::access))
        .route("/api/templates", post(table::template_save))
        .route("/api/templates/{id}/delete", post(table::template_delete))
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
        .route("/api/backups", get(table::backups))
        .route("/api/backups/{name}/{what}", post(table::backup_action))
        .route("/api/logs", get(table::logs))
        .route("/api/gate", get(table::gate))
        .route("/api/live-truth", get(crate::live_truth::route_live_truth))
        .route("/api/diagnostics", get(diagnostics::diagnostics))
        .route("/api/telemetry", get(diagnostics::telemetry))
        .route("/api/metrics/catalog", get(diagnostics::metrics_catalog))
        .route("/api/metrics/compare", get(diagnostics::metrics_compare))
        .route("/api/bob", get(diagnostics::bob_ask))
        .route("/api/passwords", post(table::passwords))
        .route("/api/friends", get(table::friends_list))
        .route("/api/friends/add", post(table::friends_add))
        .route("/api/friends/remove", post(table::friends_remove))
        .route("/api/friends/allow", post(table::friends_allow))
        .route("/api/friends/check", post(friends::friends_check))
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

/// Routes that are not owner actions, and why. A route that is neither a `table::` adapter
/// nor listed here fails `api::tests::website_routes_and_cli_verbs_go_through_the_table`.
#[cfg(test)]
pub const NOT_COMMANDS: &[(&str, &str)] = &[
    ("/", "page"),
    ("/access", "page"),
    ("/games", "page"),
    ("/ark", "page"),
    ("/server/{id}", "page"),
    ("/assets/app.js", "static asset"),
    ("/assets/app.css", "static asset"),
    ("/art/{name}", "static asset"),
    ("/icons/{file}", "static asset"),
    ("/maps-art/{file}", "static asset"),
    ("/auth/google", "sign-in"),
    ("/auth/google/callback", "sign-in"),
    ("/invite/{token}", "sign-in by invite link"),
    ("/internal/dynamic-config", "loopback config ARK itself reads"),
    ("/api/auth/info", "sign-in"),
    ("/api/me", "sign-in: who the caller is and what they were given"),
    ("/api/rent", "new people asking for a server; no command reads or writes it"),
    ("/api/rent/", "new people asking for a server; no command reads or writes it"),
    ("/api/login", "sign-in"),
    ("/api/logout", "sign-in"),
    ("/api/events", "page refresh stream"),
    ("/api/map/{map}/atlas.json", "map art data for the website's map view"),
    ("/api/client/info", "client download page"),
    ("/api/client/dll", "client download"),
    ("/api/client/pack.zip", "client download"),
    ("/api/client/jonspatch.zip", "client download"),
    ("/api/client/payload/latest", "loader update feed"),
    ("/api/client/payload/v/{ver}/manifest", "loader update feed"),
    ("/api/client/payload/v/{ver}/dll", "loader update feed"),
    ("/api/client/status", "game client upload"),
    ("/api/client-report", "game client upload"),
    ("/api/client-timeline", "game client upload"),
    (ark_contracts::diag_report::INGEST_PATH, "opt-in diagnostics upload (read with `ark diag-reports`)"),
    ("/api/analytics", "read-only chart data for the website"),
    ("/api/live-truth", "owner-only live-truth snapshot and drift report"),
    ("/api/diagnostics", "read-only chart data for the website"),
    ("/api/telemetry", "read-only chart data for the website"),
    ("/api/metrics/catalog", "read-only chart data for the website"),
    ("/api/metrics/compare", "read-only chart data for the website"),
    ("/api/bob", "@bob chat helper preview"),
    ("/api/friends/check", "blinded pre-join friends check for the OpenARK app (rate-limited, zero PII)"),
    ("/api/hub/", "Pelican multi-game hub (other games, not the ARK cluster)"),
];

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

/// Map pictures for the site: ARK promotional art from its Steam pages.
async fn art(axum::extract::Path(name): axum::extract::Path<String>) -> Response {
    macro_rules! art {
        ($($map:literal),*) => {
            match name.as_str() {
                $(concat!($map, ".jpg") => Some(include_bytes!(concat!("../../static/art/", $map, ".jpg")).as_slice()),
                concat!($map, "-s.jpg") => Some(include_bytes!(concat!("../../static/art/", $map, "-s.jpg")).as_slice()),)*
                _ => None,
            }
        };
    }
    match art!("TheIsland", "Ragnarok", "Aberration_P", "Extinction", "Genesis", "Gen2",
        "ARK", "Minecraft", "Terraria", "Factorio", "Valheim", "Palworld", "Satisfactory", "Zomboid", "VRising", "Enshrouded", "CoreKeeper") {
        Some(bytes) => ([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "public, max-age=604800")], bytes.to_vec()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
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
mod roles_tests;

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
