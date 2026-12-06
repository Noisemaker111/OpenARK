//! Headless Pelican Panel + Wings engine bridge for the unified Game Servers Hub.
//!
//! Reads `/srv/ark/pelican-api.json` (mode 600, created on the VPS) and calls Pelican's
//! local Application & Client APIs on `127.0.0.1:8090` so all non-ARK game servers
//! (Minecraft, Palworld, Valheim, Terraria, Factorio, Satisfactory, etc.) live inside
//! the exact same UI, login, and domain (`gameservers.noisemakerjon.com`) as ARK.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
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

fn curl_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n'], "")
}

/// Executes an HTTP request against local Pelican using `curl --config -` so API tokens
/// never appear in `/proc/<pid>/cmdline`.
async fn http_call(
    method: &str,
    url: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    body: Option<&[u8]>,
    timeout_secs: u64,
) -> Result<(u16, Vec<u8>), String> {
    use tokio::io::AsyncWriteExt;

    let mut cfg = format!(
        "request = \"{}\"\nurl = \"{}\"\nheader = \"Accept: application/json\"\nwrite-out = \"\\n%{{http_code}}\"\n",
        curl_escape(method),
        curl_escape(url),
    );
    if let Some(t) = token {
        cfg.push_str(&format!("header = \"Authorization: Bearer {}\"\n", curl_escape(t)));
    }
    if let Some(ct) = content_type {
        cfg.push_str(&format!("header = \"Content-Type: {}\"\n", curl_escape(ct)));
    }

    // For large or binary/JSON payloads, write to a temp file in /tmp with 0600 or pass via --data-binary @-
    // Since config itself uses stdin (`--config -`), write request body to a short-lived temp file when present.
    let mut temp_path: Option<std::path::PathBuf> = None;
    if let Some(b) = body {
        let p = std::env::temp_dir().join(format!(
            "pelican-body-{}-{}.tmp",
            std::process::id(),
            crate::random_token(8)
        ));
        tokio::fs::write(&p, b).await.map_err(|e| format!("temp body write: {e}"))?;
        cfg.push_str(&format!("data-binary = \"@{}\"\n", curl_escape(&p.to_string_lossy())));
        temp_path = Some(p);
    }

    let mut child = tokio::process::Command::new("curl")
        .args(["-sS", "-m", &timeout_secs.to_string(), "--config", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn curl: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(cfg.as_bytes()).await;
    }
    let out = child.wait_with_output().await.map_err(|e| format!("curl wait: {e}"))?;
    if let Some(p) = temp_path {
        let _ = tokio::fs::remove_file(p).await;
    }

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Pelican engine unreachable: {}", err.trim()));
    }

    let raw = out.stdout;
    let Some(nl) = raw.iter().rposition(|&b| b == b'\n') else {
        return Err("invalid response from Pelican engine".into());
    };
    let status: u16 = String::from_utf8_lossy(&raw[nl + 1..]).trim().parse().unwrap_or(500);
    Ok((status, raw[..nl].to_vec()))
}

fn extract_pelican_error(status: u16, body: &[u8]) -> String {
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

async fn app_json(cfg: &PelicanConfig, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let url = format!("{}{}", cfg.base_url.trim_end_matches('/'), path);
    let bytes = body.map(|v| serde_json::to_vec(v).unwrap_or_default());
    let (status, out) = http_call(
        method,
        &url,
        Some(&cfg.app_token),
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

async fn client_json(cfg: &PelicanConfig, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let url = format!("{}{}", cfg.base_url.trim_end_matches('/'), path);
    let bytes = body.map(|v| serde_json::to_vec(v).unwrap_or_default());
    let (status, out) = http_call(
        method,
        &url,
        Some(&cfg.client_token),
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

async fn client_text(cfg: &PelicanConfig, method: &str, path: &str, body: Option<&[u8]>, content_type: Option<&str>) -> Result<String, String> {
    let url = format!("{}{}", cfg.base_url.trim_end_matches('/'), path);
    let (status, out) = http_call(method, &url, Some(&cfg.client_token), content_type, body, 25).await?;
    if status >= 400 {
        return Err(extract_pelican_error(status, &out));
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

#[derive(Serialize)]
pub struct HubNodeSummary {
    pub id: u64,
    pub name: String,
    pub fqdn: String,
    pub sftp_port: u64,
    pub memory_mb: u64,
    pub disk_mb: u64,
    pub free_ports: Vec<u64>,
}

#[derive(Serialize)]
pub struct HubServerSummary {
    pub internal_id: u64,
    pub identifier: String,
    pub uuid: String,
    pub name: String,
    pub description: String,
    pub egg_name: String,
    pub address: String,
    pub port: u64,
    pub state: String,
    pub is_installing: bool,
    pub cpu_pct: f64,
    pub ram_bytes: u64,
    pub ram_limit_mb: u64,
    pub disk_bytes: u64,
    pub disk_limit_mb: u64,
    pub uptime_ms: u64,
    pub sftp_host: String,
    pub sftp_port: u64,
}

#[derive(Serialize)]
pub struct HubEggVariable {
    pub name: String,
    pub description: String,
    pub env_variable: String,
    pub default_value: String,
    pub user_editable: bool,
    pub rules: String,
}

#[derive(Serialize)]
pub struct HubEgg {
    pub id: u64,
    pub uuid: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub docker_image: String,
    pub docker_images: Vec<(String, String)>,
    pub startup: String,
    pub default_port: u64,
    pub suggested_memory_mb: u64,
    pub variables: Vec<HubEggVariable>,
}

fn preferred_port_for_egg(egg_name: &str) -> u64 {
    let lower = egg_name.to_ascii_lowercase();
    if lower.contains("minecraft") || lower.contains("paper") || lower.contains("fabric") || lower.contains("modrinth") || lower.contains("forge") || lower.contains("purpur") {
        25565
    } else if lower.contains("palworld") {
        8211
    } else if lower.contains("valheim") {
        2456
    } else if lower.contains("factorio") {
        34197
    } else if lower.contains("terraria") || lower.contains("tmodloader") {
        7770
    } else if lower.contains("satisfactory") {
        15777
    } else if lower.contains("zomboid") {
        16261
    } else {
        25566
    }
}

fn suggested_memory_for_egg(egg_name: &str) -> u64 {
    let lower = egg_name.to_ascii_lowercase();
    if lower.contains("palworld") || lower.contains("enshrouded") || lower.contains("satisfactory") {
        6144
    } else if lower.contains("modrinth") || lower.contains("forge") || lower.contains("zomboid") || lower.contains("v rising") {
        4096
    } else if lower.contains("minecraft") || lower.contains("paper") || lower.contains("fabric") || lower.contains("valheim") {
        3072
    } else if lower.contains("terraria") || lower.contains("factorio") || lower.contains("core keeper") {
        2048
    } else {
        3072
    }
}

pub async fn fetch_overview(cfg: &PelicanConfig) -> Result<(Option<HubNodeSummary>, Vec<HubServerSummary>), String> {
    let alloc_path = format!("/api/application/nodes/{}/allocations?per_page=100", cfg.node_id);
    let (nodes_res, allocs_res, app_servers_res, client_servers_res, eggs_res) = tokio::join!(
        app_json(cfg, "GET", "/api/application/nodes", None),
        app_json(cfg, "GET", &alloc_path, None),
        app_json(cfg, "GET", "/api/application/servers?per_page=100", None),
        client_json(cfg, "GET", "/api/client?per_page=100", None),
        app_json(cfg, "GET", "/api/application/eggs?per_page=200", None),
    );

    let free_ports: Vec<u64> = allocs_res
        .ok()
        .and_then(|v| v["data"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| {
            let attr = &a["attributes"];
            if attr["assigned"].as_bool().unwrap_or(true) {
                None
            } else {
                attr["port"].as_u64()
            }
        })
        .collect();

    let node = nodes_res
        .ok()
        .and_then(|v| v["data"].as_array().and_then(|arr| arr.first()).cloned())
        .map(|n| {
            let a = &n["attributes"];
            HubNodeSummary {
                id: a["id"].as_u64().unwrap_or(cfg.node_id),
                name: a["name"].as_str().unwrap_or("Cloud-box VPS").into(),
                fqdn: a["fqdn"].as_str().unwrap_or(&cfg.public_host).into(),
                sftp_port: a["daemon_sftp"].as_u64().unwrap_or(2022),
                memory_mb: a["memory"].as_u64().unwrap_or(0),
                disk_mb: a["disk"].as_u64().unwrap_or(0),
                free_ports: free_ports.clone(),
            }
        });

    let mut egg_names: HashMap<u64, String> = HashMap::new();
    if let Ok(ev) = eggs_res {
        if let Some(arr) = ev["data"].as_array() {
            for e in arr {
                let a = &e["attributes"];
                if let (Some(id), Some(name)) = (a["id"].as_u64(), a["name"].as_str()) {
                    egg_names.insert(id, name.to_string());
                }
            }
        }
    }

    let mut app_by_uuid: HashMap<String, (u64, String)> = HashMap::new();
    if let Ok(av) = app_servers_res {
        if let Some(arr) = av["data"].as_array() {
            for s in arr {
                let a = &s["attributes"];
                if let Some(uuid) = a["uuid"].as_str() {
                    let id = a["id"].as_u64().unwrap_or(0);
                    let egg_id = a["egg"].as_u64().unwrap_or(0);
                    let egg_name = egg_names.get(&egg_id).cloned().unwrap_or_else(|| "Game Server".into());
                    app_by_uuid.insert(uuid.to_string(), (id, egg_name));
                }
            }
        }
    }

    let client_list = client_servers_res?["data"].as_array().cloned().unwrap_or_default();

    // Fetch live resources for every Pelican server concurrently.
    let mut handles = Vec::with_capacity(client_list.len());
    for item in client_list {
        let cfg = cfg.clone();
        let meta = item["attributes"].clone();
        let uuid = meta["uuid"].as_str().unwrap_or("").to_string();
        let identifier = meta["identifier"].as_str().unwrap_or("").to_string();
        let (internal_id, egg_name) = app_by_uuid
            .get(&uuid)
            .cloned()
            .unwrap_or_else(|| (meta["internal_id"].as_u64().unwrap_or(0), "Game Server".into()));
        handles.push(tokio::spawn(async move {
            let res = client_json(&cfg, "GET", &format!("/api/client/servers/{identifier}/resources"), None).await.ok();
            let ra = res.as_ref().map(|v| &v["attributes"]);
            let state = ra
                .and_then(|a| a["current_state"].as_str())
                .unwrap_or(if meta["is_installing"].as_bool().unwrap_or(false) { "installing" } else { "offline" })
                .to_string();
            let r = ra.map(|a| &a["resources"]);
            let allocs = meta["relationships"]["allocations"]["data"].as_array();
            let default_alloc = allocs.and_then(|arr| {
                arr.iter()
                    .find(|x| x["attributes"]["is_default"].as_bool().unwrap_or(false))
                    .or_else(|| arr.first())
            });
            let port = default_alloc.and_then(|a| a["attributes"]["port"].as_u64()).unwrap_or(0);
            let alias = default_alloc
                .and_then(|a| a["attributes"]["ip_alias"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&cfg.public_host);
            let address = if port > 0 { format!("{alias}:{port}") } else { alias.to_string() };
            HubServerSummary {
                internal_id,
                identifier,
                uuid,
                name: meta["name"].as_str().unwrap_or("Server").into(),
                description: meta["description"].as_str().unwrap_or("").into(),
                egg_name,
                address,
                port,
                state,
                is_installing: meta["is_installing"].as_bool().unwrap_or(false),
                cpu_pct: r.and_then(|x| x["cpu_absolute"].as_f64()).unwrap_or(0.0),
                ram_bytes: r.and_then(|x| x["memory_bytes"].as_u64()).unwrap_or(0),
                ram_limit_mb: meta["limits"]["memory"].as_u64().unwrap_or(0),
                disk_bytes: r.and_then(|x| x["disk_bytes"].as_u64()).unwrap_or(0),
                disk_limit_mb: meta["limits"]["disk"].as_u64().unwrap_or(0),
                uptime_ms: r.and_then(|x| x["uptime"].as_u64()).unwrap_or(0),
                sftp_host: meta["sftp_details"]["ip"].as_str().unwrap_or(&cfg.public_host).into(),
                sftp_port: meta["sftp_details"]["port"].as_u64().unwrap_or(2022),
            }
        }));
    }

    let mut servers = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(s) = h.await {
            servers.push(s);
        }
    }
    servers.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok((node, servers))
}

pub async fn list_eggs(cfg: &PelicanConfig) -> Result<Vec<HubEgg>, String> {
    let v = app_json(cfg, "GET", "/api/application/eggs?include=variables&per_page=200", None).await?;
    let mut out = Vec::new();
    for item in v["data"].as_array().cloned().unwrap_or_default() {
        let a = &item["attributes"];
        let name = a["name"].as_str().unwrap_or("Egg").to_string();
        let mut docker_images: Vec<(String, String)> = Vec::new();
        if let Some(obj) = a["docker_images"].as_object() {
            for (label, img) in obj {
                if let Some(s) = img.as_str() {
                    docker_images.push((label.clone(), s.to_string()));
                }
            }
        }
        let docker_image = a["docker_image"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .or_else(|| docker_images.first().map(|(_, i)| i.clone()))
            .unwrap_or_default();
        let mut variables = Vec::new();
        if let Some(vars) = a["relationships"]["variables"]["data"].as_array() {
            for var in vars {
                let va = &var["attributes"];
                let rules = if let Some(s) = va["rules"].as_str() {
                    s.to_string()
                } else if let Some(arr) = va["rules"].as_array() {
                    arr.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("|")
                } else {
                    String::new()
                };
                variables.push(HubEggVariable {
                    name: va["name"].as_str().unwrap_or("").into(),
                    description: va["description"].as_str().unwrap_or("").into(),
                    env_variable: va["env_variable"].as_str().unwrap_or("").into(),
                    default_value: va["default_value"].as_str().unwrap_or("").into(),
                    user_editable: va["user_editable"].as_bool().unwrap_or(true),
                    rules,
                });
            }
        }
        out.push(HubEgg {
            id: a["id"].as_u64().unwrap_or(0),
            uuid: a["uuid"].as_str().unwrap_or("").into(),
            default_port: preferred_port_for_egg(&name),
            suggested_memory_mb: suggested_memory_for_egg(&name),
            name,
            description: a["description"].as_str().unwrap_or("").into(),
            author: a["author"].as_str().unwrap_or("").into(),
            docker_image,
            docker_images,
            startup: a["startup"].as_str().unwrap_or("").into(),
            variables,
        });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(out)
}

#[derive(Serialize)]
pub struct EggCatalogItem {
    pub nest: String,
    pub name: String,
    pub download_url: String,
}

pub async fn fetch_egg_index(cfg: &PelicanConfig) -> Result<Vec<EggCatalogItem>, String> {
    let url = if cfg.egg_index_url.is_empty() {
        "https://eggs.pelican.dev/index.json"
    } else {
        cfg.egg_index_url.as_str()
    };
    let (status, out) = http_call("GET", url, None, None, None, 15).await?;
    if status >= 400 {
        return Err(format!("Egg catalog returned HTTP {status}"));
    }
    let v: Value = serde_json::from_slice(&out).map_err(|e| format!("bad catalog JSON: {e}"))?;
    let mut items = Vec::new();
    for nest in v["nests"].as_array().cloned().unwrap_or_default() {
        let nest_name = nest["nest_type"].as_str().unwrap_or("Other").to_string();
        for egg in nest["Eggs"].as_array().cloned().unwrap_or_default() {
            let name = egg["egg"]["name"].as_str().unwrap_or("").to_string();
            let dl = egg["download_url"].as_str().unwrap_or("").to_string();
            if !name.is_empty() && !dl.is_empty() {
                items.push(EggCatalogItem { nest: nest_name.clone(), name, download_url: dl });
            }
        }
    }
    items.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(items)
}

pub async fn import_egg_from_url(cfg: &PelicanConfig, url: &str) -> Result<Value, String> {
    let allowed = url.starts_with("https://raw.githubusercontent.com/pelican-eggs/")
        || url.starts_with("https://eggs.pelican.dev/")
        || url.starts_with("https://github.com/pelican-eggs/");
    if !allowed {
        return Err("Only official Pelican Eggs repository URLs are allowed.".into());
    }
    let (status, egg_bytes) = http_call("GET", url, None, None, None, 20).await?;
    if status >= 400 || egg_bytes.is_empty() {
        return Err(format!("Could not download egg template (HTTP {status})"));
    }
    let ct = if url.ends_with(".yaml") || url.ends_with(".yml") {
        "application/yaml"
    } else {
        "application/json"
    };
    let import_url = format!("{}/api/application/eggs/import", cfg.base_url.trim_end_matches('/'));
    let (imp_status, imp_out) = http_call("POST", &import_url, Some(&cfg.app_token), Some(ct), Some(&egg_bytes), 25).await?;
    if imp_status >= 400 {
        return Err(extract_pelican_error(imp_status, &imp_out));
    }
    serde_json::from_slice(&imp_out).map_err(|e| format!("bad import JSON: {e}"))
}

#[derive(Deserialize)]
pub struct CreateServerReq {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub egg_id: u64,
    #[serde(default)]
    pub memory_mb: Option<u64>,
    #[serde(default)]
    pub disk_mb: Option<u64>,
    #[serde(default)]
    pub cpu_pct: Option<u64>,
    #[serde(default)]
    pub port: Option<u64>,
    #[serde(default)]
    pub docker_image: Option<String>,
    #[serde(default)]
    pub environment: HashMap<String, String>,
}

pub async fn create_server(cfg: &PelicanConfig, req: CreateServerReq) -> Result<Value, String> {
    let name = req.name.trim();
    if name.is_empty() || name.len() > 100 {
        return Err("Server name must be 1–100 characters.".into());
    }
    let eggs = list_eggs(cfg).await?;
    let egg = eggs.into_iter().find(|e| e.id == req.egg_id).ok_or("Selected game template not found.")?;

    // Find a free port allocation matching requested or preferred port, else first free port.
    let allocs = app_json(cfg, "GET", &format!("/api/application/nodes/{}/allocations?per_page=100", cfg.node_id), None).await?;
    let free: Vec<(u64, u64)> = allocs["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| {
            let attr = &a["attributes"];
            if attr["assigned"].as_bool().unwrap_or(true) {
                None
            } else {
                Some((attr["id"].as_u64()?, attr["port"].as_u64()?))
            }
        })
        .collect();
    if free.is_empty() {
        return Err("No free port allocations left on this server node.".into());
    }
    let target_port = req.port.unwrap_or(egg.default_port);
    let alloc_id = free
        .iter()
        .find(|&&(_, p)| p == target_port)
        .or_else(|| free.first())
        .map(|&(id, _)| id)
        .unwrap();

    // Populate all egg environment variables with defaults + user overrides
    let mut env_map = serde_json::Map::new();
    for v in &egg.variables {
        let val = req
            .environment
            .get(&v.env_variable)
            .cloned()
            .unwrap_or_else(|| v.default_value.clone());
        env_map.insert(v.env_variable.clone(), Value::String(val));
    }
    for (k, v) in req.environment {
        env_map.insert(k, Value::String(v));
    }

    let memory = req.memory_mb.unwrap_or(egg.suggested_memory_mb).clamp(512, 16384);
    let disk = req.disk_mb.unwrap_or(10240).clamp(1024, 65536);
    let cpu = req.cpu_pct.unwrap_or(400).clamp(50, 800);
    let docker_image = req
        .docker_image
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(egg.docker_image);

    let payload = json!({
        "name": name,
        "description": req.description.trim(),
        "user": cfg.user_id,
        "egg": egg.id,
        "docker_image": docker_image,
        "startup": egg.startup,
        "environment": Value::Object(env_map),
        "limits": {
            "memory": memory,
            "swap": 0,
            "disk": disk,
            "io": 500,
            "cpu": cpu,
        },
        "feature_limits": {
            "databases": 0,
            "allocations": 1,
            "backups": 3,
        },
        "allocation": {
            "default": alloc_id,
        },
        "start_on_completion": true,
    });

    app_json(cfg, "POST", "/api/application/servers", Some(&payload)).await
}

pub async fn delete_server(cfg: &PelicanConfig, internal_id: u64) -> Result<Value, String> {
    app_json(cfg, "DELETE", &format!("/api/application/servers/{internal_id}"), None).await
}

pub async fn server_detail(cfg: &PelicanConfig, id: &str) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    let p_meta = format!("/api/client/servers/{safe}");
    let p_res = format!("/api/client/servers/{safe}/resources");
    let p_startup = format!("/api/client/servers/{safe}/startup");
    let p_backups = format!("/api/client/servers/{safe}/backups");
    let (meta, res, startup, backups) = tokio::join!(
        client_json(cfg, "GET", &p_meta, None),
        client_json(cfg, "GET", &p_res, None),
        client_json(cfg, "GET", &p_startup, None),
        client_json(cfg, "GET", &p_backups, None),
    );
    let meta = meta?;
    let a = &meta["attributes"];
    let allocs = a["relationships"]["allocations"]["data"].as_array();
    let default_alloc = allocs.and_then(|arr| {
        arr.iter()
            .find(|x| x["attributes"]["is_default"].as_bool().unwrap_or(false))
            .or_else(|| arr.first())
    });
    let port = default_alloc.and_then(|x| x["attributes"]["port"].as_u64()).unwrap_or(0);
    let alias = default_alloc
        .and_then(|x| x["attributes"]["ip_alias"].as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&cfg.public_host);
    let address = if port > 0 { format!("{alias}:{port}") } else { alias.to_string() };

    let vars: Vec<Value> = startup
        .ok()
        .and_then(|v| v["data"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|v| v["attributes"].clone())
        .collect();

    let backup_list: Vec<Value> = backups
        .ok()
        .and_then(|v| v["data"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|v| v["attributes"].clone())
        .collect();

    let res_attr = res.ok().map(|v| v["attributes"].clone()).unwrap_or(json!({}));

    Ok(json!({
        "identifier": a["identifier"],
        "uuid": a["uuid"],
        "internal_id": a["internal_id"],
        "name": a["name"],
        "description": a["description"],
        "is_installing": a["is_installing"],
        "address": address,
        "port": port,
        "sftp": a["sftp_details"],
        "limits": a["limits"],
        "state": res_attr["current_state"].as_str().unwrap_or("offline"),
        "resources": res_attr["resources"],
        "variables": vars,
        "backups": backup_list,
    }))
}

pub async fn server_power(cfg: &PelicanConfig, id: &str, signal: &str) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    if !matches!(signal, "start" | "stop" | "restart" | "kill") {
        return Err("Invalid power action.".into());
    }
    client_json(cfg, "POST", &format!("/api/client/servers/{safe}/power"), Some(&json!({ "signal": signal }))).await
}

pub async fn server_command(cfg: &PelicanConfig, id: &str, command: &str) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    let cmd = command.trim();
    if cmd.is_empty() {
        return Err("Command cannot be empty.".into());
    }
    client_json(cfg, "POST", &format!("/api/client/servers/{safe}/command"), Some(&json!({ "command": cmd }))).await
}

pub async fn server_websocket(cfg: &PelicanConfig, id: &str) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    client_json(cfg, "GET", &format!("/api/client/servers/{safe}/websocket"), None).await
}

pub async fn server_update_variable(cfg: &PelicanConfig, id: &str, key: &str, value: &str) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    client_json(
        cfg,
        "PUT",
        &format!("/api/client/servers/{safe}/startup/variable"),
        Some(&json!({ "key": key, "value": value })),
    )
    .await
}

pub async fn server_list_files(cfg: &PelicanConfig, id: &str, dir: &str) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    let d = if dir.is_empty() { "/" } else { dir };
    let v = client_json(
        cfg,
        "GET",
        &format!("/api/client/servers/{safe}/files/list?directory={}", crate::util::url_encode(d)),
        None,
    )
    .await?;
    let files: Vec<Value> = v["data"].as_array().cloned().unwrap_or_default().into_iter().map(|x| x["attributes"].clone()).collect();
    Ok(json!({ "directory": d, "files": files }))
}

pub async fn server_read_file(cfg: &PelicanConfig, id: &str, file: &str) -> Result<String, String> {
    let safe = sanitize_id(id)?;
    client_text(
        cfg,
        "GET",
        &format!("/api/client/servers/{safe}/files/contents?file={}", crate::util::url_encode(file)),
        None,
        None,
    )
    .await
}

pub async fn server_write_file(cfg: &PelicanConfig, id: &str, file: &str, content: &str) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    client_text(
        cfg,
        "POST",
        &format!("/api/client/servers/{safe}/files/write?file={}", crate::util::url_encode(file)),
        Some(content.as_bytes()),
        Some("text/plain; charset=utf-8"),
    )
    .await?;
    Ok(json!({ "ok": true }))
}

pub async fn server_create_backup(cfg: &PelicanConfig, id: &str, name: Option<&str>) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    let body = match name.filter(|s| !s.trim().is_empty()) {
        Some(n) => json!({ "name": n.trim() }),
        None => json!({}),
    };
    client_json(cfg, "POST", &format!("/api/client/servers/{safe}/backups"), Some(&body)).await
}

pub async fn server_delete_backup(cfg: &PelicanConfig, id: &str, backup_uuid: &str) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    let buuid = sanitize_id(backup_uuid)?;
    client_json(cfg, "DELETE", &format!("/api/client/servers/{safe}/backups/{buuid}"), None).await
}

fn sanitize_id(s: &str) -> Result<&str, String> {
    if !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        Ok(s)
    } else {
        Err("Invalid server identifier.".into())
    }
}
