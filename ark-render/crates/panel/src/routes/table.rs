//! The website's owner-action routes: each one only maps its URL and body onto a command
//! row (`api::COMMANDS`) and calls `via`. No logic lives here; `api::tests` checks that every
//! handler in this file calls `via` with a command that exists.
use crate::api;
use crate::state::{Shared, err};
use axum::Json;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

async fn via(app: &Shared, h: &HeaderMap, name: &str, args: Value, changing: bool) -> Response {
    let Some(e) = api::find(name) else {
        return err(StatusCode::NOT_FOUND, format!("no command `{name}`"));
    };
    match api::http::run_checked(app, h, e, args, changing).await {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

fn unknown() -> Response {
    err(StatusCode::NOT_FOUND, "unknown action")
}

pub async fn status(State(app): State<Shared>, h: HeaderMap) -> Response {
    via(&app, &h, "status", json!({}), false).await
}

pub async fn map_action(State(app): State<Shared>, h: HeaderMap, UrlPath((map, what)): UrlPath<(String, String)>) -> Response {
    let name = match what.as_str() {
        "start" => "start",
        "stop" => "stop",
        "restart" => "restart",
        "save" => "save",
        _ => return unknown(),
    };
    via(&app, &h, name, json!({ "map": map }), true).await
}

pub async fn cluster_action(State(app): State<Shared>, h: HeaderMap, UrlPath(what): UrlPath<String>) -> Response {
    let (name, args) = match what.as_str() {
        "start-all" => ("start", json!({ "map": "all" })),
        "stop-all" => ("stop", json!({ "map": "all" })),
        "restart-running" => ("restart", json!({ "map": "running" })),
        "update" => ("update", json!({})),
        "backup" => ("backup", json!({})),
        _ => return unknown(),
    };
    via(&app, &h, name, args, true).await
}

#[derive(Deserialize)]
pub struct Text {
    text: String,
    map: Option<String>,
}

pub async fn console(State(app): State<Shared>, h: HeaderMap, Json(t): Json<Text>) -> Response {
    via(&app, &h, "run", json!({ "map": t.map.unwrap_or_else(|| "all".into()), "command": t.text }), true).await
}

pub async fn broadcast(State(app): State<Shared>, h: HeaderMap, Json(t): Json<Text>) -> Response {
    via(&app, &h, "say", json!({ "message": t.text }), true).await
}

pub async fn player(State(app): State<Shared>, h: HeaderMap, UrlPath(what): UrlPath<String>, Json(t): Json<Text>) -> Response {
    let name = match what.as_str() {
        "kick" => "player kick",
        "ban" => "player ban",
        "unban" => "player unban",
        _ => return unknown(),
    };
    via(&app, &h, name, json!({ "steam_id": t.text, "map": t.map }), true).await
}

#[derive(Deserialize, Default)]
pub struct DinosQuery {
    #[serde(default)]
    refresh: Option<u8>,
}

pub async fn map_dinos(State(app): State<Shared>, h: HeaderMap, UrlPath(map): UrlPath<String>, Query(q): Query<DinosQuery>) -> Response {
    via(&app, &h, "dinos", json!({ "map": map, "cached": !q.refresh.is_some_and(|v| v != 0) }), false).await
}

pub async fn workshop(State(app): State<Shared>, h: HeaderMap, Json(ids): Json<Vec<String>>) -> Response {
    via(&app, &h, "workshop info", json!({ "ids": ids }), false).await
}

#[derive(Deserialize)]
pub struct Search {
    q: String,
}

pub async fn workshop_search(State(app): State<Shared>, h: HeaderMap, Query(s): Query<Search>) -> Response {
    via(&app, &h, "workshop search", json!({ "query": s.q }), false).await
}

pub async fn mods_status(State(app): State<Shared>, h: HeaderMap) -> Response {
    via(&app, &h, "mods status", json!({}), false).await
}

pub async fn settings_get(State(app): State<Shared>, h: HeaderMap) -> Response {
    via(&app, &h, "settings get", json!({}), false).await
}

pub async fn settings_put(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    via(&app, &h, "settings put", json!({ "patch": v }), true).await
}

#[derive(Deserialize, Default)]
pub struct HistoryQuery {
    #[serde(default)]
    limit: Option<usize>,
}

pub async fn settings_history(State(app): State<Shared>, h: HeaderMap, Query(q): Query<HistoryQuery>) -> Response {
    via(&app, &h, "settings history", json!({ "limit": q.limit.unwrap_or(30) }), false).await
}

pub async fn settings_undo(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    via(&app, &h, "settings undo", v, true).await
}

pub async fn settings_propose(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    via(&app, &h, "settings propose", v, true).await
}

pub async fn access(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    via(&app, &h, "access set", v, true).await
}

pub async fn template_save(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    via(&app, &h, "template save", v, true).await
}

pub async fn template_delete(State(app): State<Shared>, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    via(&app, &h, "template delete", json!({ "id": id }), true).await
}

pub async fn backups(State(app): State<Shared>, h: HeaderMap) -> Response {
    via(&app, &h, "backups", json!({}), false).await
}

pub async fn backup_action(State(app): State<Shared>, h: HeaderMap, UrlPath((name, what)): UrlPath<(String, String)>) -> Response {
    let cmd = match what.as_str() {
        "restore" => "backup restore",
        "delete" => "backup delete",
        _ => return unknown(),
    };
    via(&app, &h, cmd, json!({ "name": name }), true).await
}

pub async fn logs(State(app): State<Shared>, h: HeaderMap) -> Response {
    via(&app, &h, "logs", json!({}), false).await
}

pub async fn gate(State(app): State<Shared>, h: HeaderMap) -> Response {
    via(&app, &h, "gate state", json!({}), false).await
}

#[derive(Deserialize)]
pub struct Passwords {
    owner: Option<String>,
    friend: Option<String>,
}

pub async fn passwords(State(app): State<Shared>, h: HeaderMap, Json(p): Json<Passwords>) -> Response {
    let mut last = Json(json!({ "ok": true })).into_response();
    for (who, pw) in [("owner", p.owner), ("friend", p.friend)] {
        let Some(pw) = pw.filter(|p| !p.is_empty()) else { continue };
        last = via(&app, &h, "password", json!({ "who": who, "password": pw }), true).await;
        if !last.status().is_success() {
            break;
        }
    }
    last
}

pub async fn friends_list(State(app): State<Shared>, h: HeaderMap) -> Response {
    via(&app, &h, "friends list", json!({}), false).await
}

pub async fn friends_add(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    via(&app, &h, "friends add", v, true).await
}

pub async fn friends_remove(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    via(&app, &h, "friends remove", v, true).await
}

pub async fn friends_allow(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    via(&app, &h, "friends allow", v, true).await
}
