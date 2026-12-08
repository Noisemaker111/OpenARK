//! Headless Pelican Panel + Wings API client (unified app/client JSON calls) and core DTOs.
pub mod catalog;
pub mod servers;
pub mod whitelist;

pub use catalog::{play_address, play_domain, play_slug_for_egg};
pub use servers::{
    CreateServerReq, EggCatalogItem, HubEgg, HubEggVariable, HubNodeSummary, HubServerSummary,
    create_server, delete_server, fetch_egg_index, fetch_overview, import_egg_from_url, list_eggs,
    server_command, server_create_backup, server_delete_backup, server_detail, server_list_files,
    server_power, server_read_file, server_update_variable, server_websocket, server_write_file,
};
pub use whitelist::{GameWhitelistAction, server_whitelist_action, server_whitelist_get};

use crate::http::http_call;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Deserialize)]
pub struct PelicanConfig {
    pub base_url: String,
    pub public_host: String,
    pub node_id: u64,
    pub user_id: u64,
    pub app_token: String,
    pub client_token: String,
    #[serde(default)]
    pub egg_index_url: String,
}

impl PelicanConfig {
    pub fn load(ark_dir: &Path) -> Option<Self> {
        let raw = std::fs::read_to_string(ark_dir.join("pelican-api.json")).ok()?;
        serde_json::from_str(&raw).ok()
    }
}

pub(crate) fn extract_pelican_error(status: u16, body: &[u8]) -> String {
    if let Ok(v) = serde_json::from_slice::<Value>(body) {
        if let Some(arr) = v["errors"].as_array() {
            let msgs: Vec<&str> = arr.iter().filter_map(|e| e["detail"].as_str()).collect();
            if !msgs.is_empty() {
                return msgs.join("; ");
            }
        }
        if let Some(m) = v["message"].as_str() {
            return m.to_string();
        }
    }
    let txt = String::from_utf8_lossy(body);
    let snippet: String = txt.trim().chars().take(160).collect();
    if snippet.is_empty() {
        format!("Pelican returned HTTP {status}")
    } else {
        format!("HTTP {status}: {snippet}")
    }
}

async fn api_json(
    cfg: &PelicanConfig,
    token: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Result<Value, String> {
    let url = format!("{}{}", cfg.base_url.trim_end_matches('/'), path);
    let bytes = body.map(|v| serde_json::to_vec(v).unwrap_or_default());
    let (status, out) = http_call(
        method,
        &url,
        Some(token),
        bytes.as_ref().map(|_| "application/json"),
        bytes.as_deref(),
        25,
    )
    .await?;
    if status >= 400 {
        return Err(extract_pelican_error(status, &out));
    }
    if out.is_empty() || status == 204 {
        return Ok(json!({ "ok": true }));
    }
    serde_json::from_slice(&out).map_err(|e| format!("bad Pelican JSON: {e}"))
}

pub(crate) async fn app_json(cfg: &PelicanConfig, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    api_json(cfg, &cfg.app_token, method, path, body).await
}

pub(crate) async fn client_json(cfg: &PelicanConfig, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    api_json(cfg, &cfg.client_token, method, path, body).await
}

pub(crate) async fn client_text(
    cfg: &PelicanConfig,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    content_type: Option<&str>,
) -> Result<String, String> {
    let url = format!("{}{}", cfg.base_url.trim_end_matches('/'), path);
    let (status, out) = http_call(method, &url, Some(&cfg.client_token), content_type, body, 25).await?;
    if status >= 400 {
        return Err(extract_pelican_error(status, &out));
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

pub(crate) fn sanitize_id(s: &str) -> Result<&str, String> {
    if !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        Ok(s)
    } else {
        Err("Invalid server identifier.".into())
    }
}
