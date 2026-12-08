//! Cluster status, map/cluster actions, RCON console/broadcast/player commands, backups, dinos, and map atlas routes.
use crate::auth::{Role, owner_only};
use crate::bob;
use crate::config::{self, Config};
use crate::dinos;
use crate::handover;
use crate::server;
use crate::state::{Shared, collect_maps_status, err, spawn_job};
use crate::wait;
use ark_contracts::paths::MAP_ATLAS_JSON;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

fn creature_meta_index() -> &'static HashMap<String, Value> {
    static INDEX: OnceLock<HashMap<String, Value>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::new();
        for item in bob::creatures() {
            let meta = json!({
                "diet": item.diet,
                "flyer": item.flyer,
                "rideable": item.rideable,
                "icon": item.icon,
                "violent": item.violent,
                "passive": item.passive,
            });
            map.insert(item.name.to_ascii_lowercase(), meta);
        }
        map
    })
}

/// Reads `<map_dir>/map-atlas.json` (written by `livemods/atlas.rs`) and enriches any species
/// entries with static `creatures.json` metadata when helpful. Returns `None` if not yet generated.
pub fn load_map_atlas(map_dir: &Path, map: &str, title: &str) -> Result<Option<Value>, String> {
    let path = map_dir.join(MAP_ATLAS_JSON);
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let mut val: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid {MAP_ATLAS_JSON}: {e}"))?;
    let index = creature_meta_index();
    if let Some(obj) = val.as_object_mut() {
        obj.entry("map").or_insert_with(|| json!(map));
        obj.entry("title").or_insert_with(|| json!(title));
        for list_key in ["dinos", "species", "creatures", "spawns"] {
            if let Some(arr) = obj.get_mut(list_key).and_then(|v| v.as_array_mut()) {
                for entry in arr {
                    let Some(eo) = entry.as_object_mut() else { continue };
                    let cname = eo
                        .get("species")
                        .or_else(|| eo.get("name"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_ascii_lowercase());
                    if let Some(meta) = cname.and_then(|k| index.get(&k)).and_then(|m| m.as_object()) {
                        for (mk, mv) in meta {
                            eo.entry(mk.clone()).or_insert_with(|| mv.clone());
                        }
                    }
                }
            }
        }
    }
    Ok(Some(val))
}

pub async fn map_atlas(State(app): State<Shared>, h: HeaderMap, UrlPath(map): UrlPath<String>) -> Response {
    let c = app.cfg();
    let info = match c.map_info(&map).or_else(|| c.resolve_map(&map).ok()) {
        Some(i) => i,
        None => return err(StatusCode::NOT_FOUND, "that map isn't in the cluster"),
    };
    match load_map_atlas(&c.map_dir(&info.map), &info.map, &info.title) {
        Ok(Some(v)) => crate::routes::gzip_json(&h, "no-cache", &v),
        Ok(None) => err(StatusCode::NOT_FOUND, format!("map atlas not yet generated for {}", info.title)),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn status(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.session(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let c = app.cfg();
    let maps = {
        let cur = app.live_maps.read().unwrap().clone();
        if cur.is_empty() {
            drop(cur);
            let fresh = collect_maps_status(&c).await;
            *app.live_maps.write().unwrap() = fresh.clone();
            fresh
        } else {
            cur
        }
    };
    let jobs = server::JOBS.lock().unwrap().clone();
    Json(json!({
        "me": { "name": s.name, "email": s.email, "picture": s.picture, "owner": s.role == Role::Owner, "console": s.role == Role::Owner || c.friends_can_use_console },
        "installed": c.server_exe().exists(),
        "maps": maps,
        "join": { "password": c.game.server_password, "name": c.game.session_name, "host": c.public_host, "query_port": c.game.query_port },
        "jobs": jobs,
    }))
    .into_response()
}

pub async fn map_action(State(app): State<Shared>, h: HeaderMap, UrlPath((map, what)): UrlPath<(String, String)>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Some(info) = app.cfg().map_info(&map) else { return err(StatusCode::NOT_FOUND, "that map isn't in the cluster") };
    let (map, title) = (info.map, info.title);
    match what.as_str() {
        "start" => spawn_job(&app, &s, &format!("start {title}"), Some(&map.clone()), move |c| async move { server::start(&c, &map).await }),
        "stop" => spawn_job(&app, &s, &format!("stop {title}"), Some(&map.clone()), move |c| async move {
            server::stop(&c, &map).await?;
            server::backup(&c, &format!("stop-{map}")).await.map(|_| ())
        }),
        "restart" => spawn_job(&app, &s, &format!("handover {title}"), Some(&map.clone()), move |c| async move {
            handover::handover_map(&c, &map).await
        }),
        "save" => {
            app.audit(&s, &format!("save {title}"));
            match server::rcon(&app.cfg(), &map, "SaveWorld").await {
                Ok(r) => Json(json!({ "reply": r })).into_response(),
                Err(e) => err(StatusCode::BAD_GATEWAY, e),
            }
        }
        _ => err(StatusCode::NOT_FOUND, "unknown action"),
    }
}

pub async fn cluster_action(State(app): State<Shared>, h: HeaderMap, UrlPath(what): UrlPath<String>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match what.as_str() {
        "start-all" => spawn_job(&app, &s, "start every map", None, |c| async move {
            for m in c.cluster_maps() {
                server::start(&c, &m.map).await?;
            }
            Ok(())
        }),
        "stop-all" => spawn_job(&app, &s, "stop every map", None, |c| async move {
            for m in server::running(&c).await {
                server::stop(&c, &m).await?;
            }
            server::backup(&c, "stop-all").await.map(|_| ())
        }),
        "restart-running" => spawn_job(&app, &s, "handover the running maps", None, |c| async move {
            let was = server::running(&c).await;
            for m in &was {
                handover::handover_map(&c, m).await?;
            }
            Ok(())
        }),
        "update" => spawn_job(&app, &s, "update", None, |c| async move {
            let was = server::running(&c).await;
            for m in &was {
                let _ = server::rcon(&c, m, "SaveWorld").await;
            }
            server::backup(&c, "update").await?;
            server::update(&c).await?;
            for m in &was {
                handover::handover_map(&c, m).await?;
            }
            Ok(())
        }),
        "backup" => spawn_job(&app, &s, "backup", None, |c| async move {
            for m in server::running(&c).await {
                let _ = server::rcon(&c, &m, "SaveWorld").await;
            }
            server::backup(&c, "manual").await.map(|_| ())
        }),
        _ => err(StatusCode::NOT_FOUND, "unknown action"),
    }
}

#[derive(Deserialize)]
pub struct Text {
    text: String,
    map: Option<String>,
}

async fn on_maps(c: &Config, map: Option<&str>, cmd: &str) -> Result<Vec<Value>, Response> {
    let targets: Vec<String> = match map {
        Some(m) => match c.map_info(m) {
            Some(i) => vec![i.map],
            None => return Err(err(StatusCode::NOT_FOUND, "that map isn't in the cluster")),
        },
        None => server::running(c).await,
    };
    if targets.is_empty() {
        return Err(err(StatusCode::BAD_GATEWAY, "no map is running"));
    }
    let mut out = vec![];
    for m in targets {
        let r = match wait::target_from_cluster_map(c, &m) {
            Ok(target) => {
                let cmd_owned = cmd.to_string();
                tokio::task::spawn_blocking(move || wait::run_with_output(&target, &cmd_owned))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|res| res)
            }
            Err(e) => Err(e),
        };
        let title = c.map_info(&m).map(|i| i.title).unwrap_or(m);
        out.push(json!({ "map": title, "reply": r.unwrap_or_else(|e| format!("({e})")) }));
    }
    Ok(out)
}

pub async fn console(State(app): State<Shared>, h: HeaderMap, Json(t): Json<Text>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let c = app.cfg();
    if s.role != Role::Owner && !c.friends_can_use_console {
        return err(StatusCode::FORBIDDEN, "the console is owner only");
    }
    let cmd = t.text.trim().replace(['\r', '\n'], " ");
    app.audit(&s, &format!("console ({}): {cmd}", t.map.as_deref().unwrap_or("all maps")));
    match on_maps(&c, t.map.as_deref(), &cmd).await {
        Ok(r) => Json(json!({ "replies": r })).into_response(),
        Err(r) => r,
    }
}

pub async fn broadcast(State(app): State<Shared>, h: HeaderMap, Json(t): Json<Text>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let msg = t.text.trim().replace(['\r', '\n'], " ");
    app.audit(&s, &format!("broadcast: {msg}"));
    match on_maps(&app.cfg(), None, &format!("Broadcast {msg} ({})", s.name)).await {
        Ok(r) => Json(json!({ "replies": r })).into_response(),
        Err(r) => r,
    }
}

pub async fn player(State(app): State<Shared>, h: HeaderMap, UrlPath(what): UrlPath<String>, Json(t): Json<Text>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if !config::valid_mod_id(&t.text) {
        return err(StatusCode::BAD_REQUEST, "not a Steam id");
    }
    let cmd = match what.as_str() {
        "kick" => "KickPlayer",
        "ban" => "BanPlayer",
        "unban" => "UnbanPlayer",
        _ => return err(StatusCode::NOT_FOUND, "unknown action"),
    };
    app.audit(&s, &format!("{what} {} on {}", t.text, t.map.as_deref().unwrap_or("every running map")));
    let map = if what == "kick" { t.map.as_deref() } else { None };
    match on_maps(&app.cfg(), map, &format!("{cmd} {}", t.text)).await {
        Ok(r) => Json(json!({ "replies": r })).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize, Default)]
pub struct DinosQuery {
    #[serde(default)]
    refresh: Option<u8>,
}

pub async fn map_dinos(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(map): UrlPath<String>,
    Query(q): Query<DinosQuery>,
) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let refresh = q.refresh.is_some_and(|v| v != 0);
    match dinos::read_census(&app.cfg(), &map, refresh).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn backups(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    Json(json!({ "backups": server::list_backups(&app.cfg()) })).into_response()
}

pub async fn backup_action(State(app): State<Shared>, h: HeaderMap, UrlPath((name, what)): UrlPath<(String, String)>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Err(r) = owner_only(&s) {
        return r;
    }
    if !server::valid_backup_name(&name) {
        return err(StatusCode::BAD_REQUEST, "no such backup");
    }
    match what.as_str() {
        "restore" => spawn_job(&app, &s, &format!("restore {name}"), None, move |c| async move { server::restore(&c, &name).await }),
        "delete" => {
            app.audit(&s, &format!("delete backup {name}"));
            match std::fs::remove_file(app.cfg().backups_dir().join(&name)) {
                Ok(()) => Json(json!({ "ok": true })).into_response(),
                Err(e) => err(StatusCode::NOT_FOUND, e.to_string()),
            }
        }
        _ => err(StatusCode::NOT_FOUND, "unknown action"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_map_atlas_returns_none_when_missing_and_merges_creatures_metadata() {
        let dir = std::env::temp_dir().join(format!("ark-panel-atlas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(load_map_atlas(&dir, "TheIsland", "The Island").unwrap(), None);

        std::fs::write(
            dir.join(MAP_ATLAS_JSON),
            r#"{"bounds":{"min_x":-400000,"max_x":400000},"species":[{"name":"Rex","count":14},{"name":"UnknownModDino","count":2}]}"#,
        )
        .unwrap();
        let atlas = load_map_atlas(&dir, "TheIsland", "The Island").unwrap().unwrap();
        assert_eq!(atlas["map"], "TheIsland");
        assert_eq!(atlas["title"], "The Island");
        assert_eq!(atlas["bounds"]["min_x"], -400000);
        assert_eq!(atlas["species"][0]["diet"], "carnivore");
        assert_eq!(atlas["species"][0]["rideable"], true);
        assert_eq!(atlas["species"][0]["icon"], "rex");
        assert_eq!(atlas["species"][0]["count"], 14);
        assert_eq!(atlas["species"][1]["name"], "UnknownModDino");
        assert!(atlas["species"][1].get("diet").is_none());

        // Also verify livemods v2 `dinos` array enrichment (matching by `species` or `name`).
        std::fs::write(
            dir.join(MAP_ATLAS_JSON),
            r#"{"version":2,"dinos":[{"species":"Rex","name":"Rex","wild_count":31},{"species":"Argentavis","wild_count":18},{"species":"CustomModDino","wild_count":4}]}"#,
        )
        .unwrap();
        let v2 = load_map_atlas(&dir, "TheIsland", "The Island").unwrap().unwrap();
        assert_eq!(v2["dinos"][0]["diet"], "carnivore");
        assert_eq!(v2["dinos"][0]["rideable"], true);
        assert_eq!(v2["dinos"][0]["icon"], "rex");
        assert_eq!(v2["dinos"][1]["flyer"], true);
        assert_eq!(v2["dinos"][1]["rideable"], true);
        assert!(v2["dinos"][2].get("diet").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
