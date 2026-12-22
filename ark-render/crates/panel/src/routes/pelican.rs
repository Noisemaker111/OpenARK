//! Thin Pelican + multi-game hub HTTP routes behind the per-server role checks `on_server` and `over_everything`.
use crate::auth::{Role, Session, password_login_allowed};
use crate::people::{self, Perm};
use crate::config;
use crate::pelican;
use crate::server;
use crate::state::{App, Shared, err};
use crate::steam;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{Value, json};

fn require_pelican(app: &App) -> Result<&pelican::PelicanConfig, Response> {
    app.pelican
        .as_ref()
        .ok_or_else(|| err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured"))
}

/// The caller, with their role on server `id`, if that role covers `need`. A server they
/// weren't given answers like one that refuses them, so guessing ids tells nothing.
fn on_server(app: &App, h: &HeaderMap, id: &str, need: Perm, changing: bool) -> Result<Session, Response> {
    let mut s = app.signed_in(h, changing)?;
    match people::role_on(&s.grants, id) {
        Some(role) if role.allows(need) => {
            s.role = role;
            Ok(s)
        }
        _ => Err(err(StatusCode::FORBIDDEN, "you can't do that on this server")),
    }
}

/// Creating, importing and deleting servers belongs to an Owner of every server.
fn over_everything(app: &App, h: &HeaderMap, changing: bool) -> Result<Session, Response> {
    let mut s = app.signed_in(h, changing)?;
    if !people::owns_everything(&s.grants) {
        return Err(err(StatusCode::FORBIDDEN, "only an Owner of every server can do that"));
    }
    s.role = Role::Owner;
    Ok(s)
}

pub async fn hub_overview(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.signed_in(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Some(pcfg) = app.pelican.as_ref() else {
        return Json(json!({ "enabled": false, "node": Value::Null, "servers": [] })).into_response();
    };
    match pelican::fetch_overview(pcfg).await {
        Ok((node, mut servers)) => {
            servers.retain(|x| people::role_on(&s.grants, &x.identifier).is_some());
            let node = (!servers.is_empty() || people::owns_everything(&s.grants)).then_some(node).flatten();
            Json(json!({ "enabled": true, "node": node, "servers": servers })).into_response()
        }
        Err(e) => Json(json!({ "enabled": true, "error": e, "node": Value::Null, "servers": [] })).into_response(),
    }
}

pub async fn hub_eggs(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = over_everything(&app, &h, false) {
        return r;
    }
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::list_eggs(pcfg).await {
        Ok(eggs) => Json(json!({ "eggs": eggs })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn hub_egg_index(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = over_everything(&app, &h, false) {
        return r;
    }
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::fetch_egg_index(pcfg).await {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct ImportEggReq {
    url: String,
}

pub async fn hub_import_egg(State(app): State<Shared>, h: HeaderMap, Json(body): Json<ImportEggReq>) -> Response {
    let s = match over_everything(&app, &h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::import_egg_from_url(pcfg, &body.url).await {
        Ok(v) => {
            app.audit(&s, &format!("import game template {}", body.url));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn hub_create_server(
    State(app): State<Shared>,
    h: HeaderMap,
    Json(body): Json<pelican::CreateServerReq>,
) -> Response {
    let s = match over_everything(&app, &h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let name = body.name.clone();
    match pelican::create_server(pcfg, body).await {
        Ok(v) => {
            app.audit(&s, &format!("create game server {name}"));
            app.notify("status");
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn hub_delete_server(State(app): State<Shared>, h: HeaderMap, UrlPath(id): UrlPath<u64>) -> Response {
    let s = match over_everything(&app, &h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::delete_server(pcfg, id).await {
        Ok(v) => {
            app.audit(&s, &format!("delete game server #{id}"));
            app.notify("status");
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn hub_server_detail(State(app): State<Shared>, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    let s = match on_server(&app, &h, &id, Perm::View, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_detail(pcfg, &id).await {
        Ok(mut v) => {
            if s.role != Role::Owner {
                hide_secret_variables(&mut v);
            }
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// Start-up variables such as a remote console password are an Owner's to see.
fn hide_secret_variables(v: &mut Value) {
    for var in v["variables"].as_array_mut().into_iter().flatten() {
        let key = var["env_variable"].as_str().unwrap_or("").to_ascii_uppercase();
        if ["PASS", "TOKEN", "SECRET", "KEY"].iter().any(|w| key.contains(w)) {
            var["server_value"] = json!("(hidden)");
            var["default_value"] = json!("(hidden)");
        }
    }
}

#[derive(Deserialize)]
pub struct PowerReq {
    signal: String,
}

pub async fn hub_server_power(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<PowerReq>,
) -> Response {
    let s = match on_server(&app, &h, &id, Perm::Manage, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_power(pcfg, &id, &body.signal).await {
        Ok(v) => {
            app.audit(&s, &format!("game server {id} {}", body.signal));
            app.notify("status");
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct HubCmdReq {
    command: String,
}

pub async fn hub_server_command(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<HubCmdReq>,
) -> Response {
    let s = match on_server(&app, &h, &id, Perm::Own, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_command(pcfg, &id, &body.command).await {
        Ok(v) => {
            app.audit(&s, &format!("game server {id} cmd: {}", body.command.trim()));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn hub_server_ws(State(app): State<Shared>, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    if let Err(r) = on_server(&app, &h, &id, Perm::Own, false) {
        return r;
    }
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_websocket(pcfg, &id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct VarReq {
    key: String,
    value: String,
}

pub async fn hub_server_variable(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<VarReq>,
) -> Response {
    let s = match on_server(&app, &h, &id, Perm::Own, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_update_variable(pcfg, &id, &body.key, &body.value).await {
        Ok(v) => {
            app.audit(&s, &format!("game server {id} set {}", body.key));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

#[derive(Deserialize)]
pub struct DirQuery {
    #[serde(default)]
    directory: String,
}

pub async fn hub_server_files(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<DirQuery>,
) -> Response {
    if let Err(r) = on_server(&app, &h, &id, Perm::Manage, false) {
        return r;
    }
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_list_files(pcfg, &id, &q.directory).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct FileQuery {
    file: String,
}

pub async fn hub_server_file_read(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<FileQuery>,
) -> Response {
    if let Err(r) = on_server(&app, &h, &id, Perm::Own, false) {
        return r;
    }
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_read_file(pcfg, &id, &q.file).await {
        Ok(content) => Json(json!({ "file": q.file, "content": content })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct FileWriteReq {
    file: String,
    content: String,
}

pub async fn hub_server_file_write(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<FileWriteReq>,
) -> Response {
    let s = match on_server(&app, &h, &id, Perm::Own, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_write_file(pcfg, &id, &body.file, &body.content).await {
        Ok(v) => {
            app.audit(&s, &format!("game server {id} edit {}", body.file));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct BackupCreateReq {
    #[serde(default)]
    name: Option<String>,
}

pub async fn hub_server_backup_create(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<BackupCreateReq>,
) -> Response {
    let s = match on_server(&app, &h, &id, Perm::Manage, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_create_backup(pcfg, &id, body.name.as_deref()).await {
        Ok(v) => {
            app.audit(&s, &format!("game server {id} backup"));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn hub_server_backup_delete(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath((id, backup_uuid)): UrlPath<(String, String)>,
) -> Response {
    let s = match on_server(&app, &h, &id, Perm::Own, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_delete_backup(pcfg, &id, &backup_uuid).await {
        Ok(v) => {
            app.audit(&s, &format!("game server {id} delete backup {backup_uuid}"));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn hub_whitelist_get(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.session(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let c = app.cfg();
    let owner = people::owns_everything(&s.grants);
    let live_maps = app.live_maps.read().unwrap().clone();
    let mut online_players: Vec<Value> = Vec::new();
    for m in &live_maps {
        for p in m["players"].as_array().into_iter().flatten() {
            online_players.push(json!({ "name": p["name"], "id": p["id"], "map": m["title"] }));
        }
    }
    Json(json!({
        "owner": owner,
        "google_enabled": app.google.is_some(),
        "allow_password_login": password_login_allowed(&app, &c),
        "owner_emails": if owner { Some(&c.owner_emails) } else { None },
        "friend_emails": if owner { Some(&c.friend_emails) } else { None },
        "ark": {
            "enabled": c.ark_whitelist_enabled,
            "entries": if owner { serde_json::to_value(&c.ark_whitelist).unwrap_or_else(|_| json!([])) } else { json!([]) },
            "admins": if owner { serde_json::to_value(&c.admins).unwrap_or_else(|_| json!([])) } else { json!([]) },
            "online_players": online_players,
        }
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct ArkWhitelistReq {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    add: Option<String>,
    #[serde(default)]
    add_name: Option<String>,
    #[serde(default)]
    remove: Option<String>,
}

pub async fn hub_whitelist_ark_update(
    State(app): State<Shared>,
    h: HeaderMap,
    Json(body): Json<ArkWhitelistReq>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) if s.role.allows(Perm::Own) => s,
        Ok(_) => return err(StatusCode::FORBIDDEN, "only an Owner can change who may join"),
        Err(r) => return r,
    };
    let mut c = app.cfg();
    let mut rcon_cmds: Vec<String> = Vec::new();
    let mut restart_needed = false;
    let mut audit_msg = String::new();

    if let Some(on) = body.enabled {
        if c.ark_whitelist_enabled != on {
            c.ark_whitelist_enabled = on;
            restart_needed = true;
            audit_msg = format!("ARK whitelist {}", if on { "enabled" } else { "disabled" });
        }
    }

    if let Some(raw_add) = body.add.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
        let (steam_id, resolved_name) = match steam::resolve_steam_player(raw_add).await {
            Ok(pair) => pair,
            Err(e) => return err(StatusCode::BAD_REQUEST, e),
        };
        let label = body
            .add_name
            .as_deref()
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(String::from)
            .or_else(|| (!resolved_name.is_empty()).then_some(resolved_name))
            .unwrap_or_else(|| steam_id.clone());
        if let Some(existing) = c.ark_whitelist.iter_mut().find(|e| e.steam_id == steam_id) {
            existing.name = label.clone();
        } else {
            c.ark_whitelist.push(config::WhitelistEntry { steam_id: steam_id.clone(), name: label.clone() });
        }
        rcon_cmds.push(format!("AllowPlayerToJoinNoCheck {steam_id}"));
        audit_msg = format!("whitelist ARK player {label} ({steam_id})");
    }

    if let Some(rem) = body.remove.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
        let before = c.ark_whitelist.len();
        c.ark_whitelist.retain(|e| e.steam_id != rem);
        if c.ark_whitelist.len() != before {
            rcon_cmds.push(format!("DisallowPlayerToJoinNoCheck {rem}"));
            audit_msg = format!("remove ARK whitelist {rem}");
        }
    }

    if let Err(e) = app.save(c.clone()) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    let _ = server::write_ark_whitelist_files(&c);
    for info in c.cluster_maps() {
        let _ = server::write_start_script(&c, &info.map);
    }

    if !rcon_cmds.is_empty() {
        let running = server::running(&c).await;
        let mut handles = Vec::new();
        for map in running {
            let c2 = c.clone();
            let cmds = rcon_cmds.clone();
            handles.push(tokio::spawn(async move {
                for cmd in cmds {
                    let _ = server::rcon(&c2, &map, &cmd).await;
                }
            }));
        }
        for h in handles {
            let _ = h.await;
        }
    }

    if !audit_msg.is_empty() {
        app.audit(&s, &audit_msg);
    }

    Json(json!({
        "ok": true,
        "enabled": c.ark_whitelist_enabled,
        "entries": c.ark_whitelist,
        "restart_needed": restart_needed,
    }))
    .into_response()
}

pub async fn hub_server_whitelist_get(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    if let Err(r) = on_server(&app, &h, &id, Perm::View, false) {
        return r;
    }
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    match pelican::server_whitelist_get(pcfg, &id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn hub_server_whitelist_post(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<pelican::GameWhitelistAction>,
) -> Response {
    let s = match on_server(&app, &h, &id, Perm::Manage, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let pcfg = match require_pelican(&app) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let desc = format!("game server {id} whitelist {} {}", body.action, body.player.as_deref().unwrap_or(""));
    match pelican::server_whitelist_action(pcfg, &id, body).await {
        Ok(v) => {
            app.audit(&s, desc.trim());
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}
