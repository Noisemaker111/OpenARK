//! Cluster status, map actions, live settings apply, saves, mods, dinos, map atlas, backups, logs, and diagnostics routes.
use crate::auth::{Role, owner_only, password_login_allowed};
use crate::bob;
use crate::config::{self, Config, Template};
use crate::dinos;
use crate::env;
use crate::gate;
use crate::handover;
use crate::modinstall;
use crate::mods;
use crate::routes::client::{check_report_token, client_reports_dir, load_recent_client_reports};
use crate::server;
use crate::state::{Shared, collect_maps_status, err, installed_maps, spawn_job};
use crate::steam;
use crate::util;
use crate::wait;
use ark_contracts::paths::{ARKFIX_LOADED_JSON, LIVEMODS_LOADED_JSON, SERVER_DIAG_JSONL};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const CREATURES_JSON: &str = include_str!("../../web/src/data/creatures.json");

fn creature_meta_index() -> &'static HashMap<String, Value> {
    static INDEX: OnceLock<HashMap<String, Value>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::new();
        if let Ok(arr) = serde_json::from_str::<Vec<Value>>(CREATURES_JSON) {
            for item in arr {
                if let Some(name) = item["name"].as_str() {
                    let meta = json!({
                        "diet": item["diet"],
                        "flyer": item["flyer"],
                        "rideable": item["rideable"],
                        "icon": item["icon"],
                        "violent": item["violent"],
                        "passive": item["passive"],
                    });
                    map.insert(name.to_ascii_lowercase(), meta);
                }
            }
        }
        map
    })
}

/// Reads `<map_dir>/map-atlas.json` (written by `livemods/atlas.rs`) and enriches any species
/// entries with static `creatures.json` metadata when helpful. Returns `None` if not yet generated.
pub fn load_map_atlas(map_dir: &Path, map: &str, title: &str) -> Result<Option<Value>, String> {
    let path = map_dir.join("map-atlas.json");
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("read {}: {e}", path.display())),
    };
    let mut val: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid map-atlas.json: {e}"))?;
    let index = creature_meta_index();
    if let Some(obj) = val.as_object_mut() {
        obj.entry("map").or_insert_with(|| json!(map));
        obj.entry("title").or_insert_with(|| json!(title));
        for list_key in ["species", "creatures", "spawns"] {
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
    if !check_report_token(&c, &h) {
        if let Err(r) = app.session(&h, false) {
            return r;
        }
    }
    let info = match c.map_info(&map).or_else(|| c.resolve_map(&map).ok()) {
        Some(i) => i,
        None => return err(StatusCode::NOT_FOUND, "that map isn't in the cluster"),
    };
    match load_map_atlas(&c.map_dir(&info.map), &info.map, &info.title) {
        Ok(Some(v)) => ([(header::CACHE_CONTROL, "no-cache")], Json(v)).into_response(),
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

pub async fn get_settings(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.session(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let c = app.cfg();
    let owner = s.role == Role::Owner;
    let mut g = serde_json::to_value(&c.game).unwrap();
    if !owner {
        g["admin_password"] = Value::Null;
        g["extra_args"] = Value::Null;
    }
    let c2 = c.clone();
    let installed = tokio::task::spawn_blocking(move || installed_maps(&c2)).await.unwrap_or_default();
    Json(json!({
        "game": g,
        "friends_can_use_console": c.friends_can_use_console,
        "google_enabled": app.google.is_some(),
        "allow_password_login": password_login_allowed(&app, &c),
        "owner_emails": if owner { json!(c.owner_emails) } else { Value::Null },
        "friend_emails": if owner { json!(c.friend_emails) } else { Value::Null },
        "templates": c.templates,
        "official_maps": config::MAPS.iter().map(|(m, t)| json!({ "map": m, "title": t, "installed": installed.contains(m), "on": c.maps.iter().any(|x| x == m) })).collect::<Vec<_>>(),
        "custom_maps": c.custom_maps,
        "mods": c.mods,
        "admins": c.admins,
        "settings": c.settings,
        "map_settings": c.map_settings,
        "extra_ini": if owner { serde_json::to_value(&c.extra_ini).unwrap() } else { Value::Null },
        "catalog": serde_json::from_str::<Vec<Value>>(config::CATALOG).unwrap().into_iter().filter(|s| s["topic"] != "Panel").collect::<Vec<_>>(),
    }))
    .into_response()
}

pub async fn put_settings(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let owner = s.role == Role::Owner;
    let mut c = app.cfg();
    let bad = |e: String| err(StatusCode::BAD_REQUEST, e);
    if let Some(new) = v.get("game").and_then(|g| g.as_object()) {
        let mut g = serde_json::to_value(&c.game).unwrap();
        for (k, val) in new {
            if !owner && (k == "admin_password" || k == "extra_args" || k.ends_with("port")) {
                continue;
            }
            if g.get(k).is_some() && !val.is_null() {
                g[k] = val.clone();
            }
        }
        match serde_json::from_value(g) {
            Ok(g) => c.game = g,
            Err(e) => return bad(e.to_string()),
        }
    }
    let known: std::collections::HashSet<String> = config::catalog()
        .iter()
        .filter(|x| x.topic != "Panel")
        .map(|x| config::setting_key(&x.file, &x.section, &x.name))
        .collect();
    if let Some(new) = v.get("settings").and_then(|s| s.as_object()) {
        for (k, val) in new {
            if !known.contains(k) {
                return bad(format!("unknown setting {k}"));
            }
            match val.as_str().map(str::trim) {
                Some("") | None => {
                    c.settings.remove(k);
                }
                Some(x) => {
                    c.settings.insert(k.clone(), x.to_string());
                }
            }
        }
    }
    if let Some(new_maps) = v.get("map_settings").and_then(|s| s.as_object()) {
        for (map_name, map_val) in new_maps {
            if c.map_info(map_name).is_none() {
                continue;
            }
            let Some(obj) = map_val.as_object() else { continue };
            let entry = c.map_settings.entry(map_name.clone()).or_default();
            for (k, val) in obj {
                if !known.contains(k) {
                    return bad(format!("unknown setting {k}"));
                }
                match val.as_str().map(str::trim) {
                    Some("") | None => {
                        entry.remove(k);
                    }
                    Some(x) => {
                        entry.insert(k.clone(), x.to_string());
                    }
                }
            }
            if entry.is_empty() {
                c.map_settings.remove(map_name);
            }
        }
    }
    let list = |key: &str| -> Option<Vec<String>> {
        v.get(key)?.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect())
    };
    if let Some(maps) = list("maps") {
        c.maps = maps;
    }
    if let Some(mods) = list("mods") {
        c.mods = mods;
    }
    if let Some(admins) = list("admins") {
        c.admins = admins;
    }
    if let Some(cm) = v.get("custom_maps") {
        match serde_json::from_value(cm.clone()) {
            Ok(cm) => c.custom_maps = cm,
            Err(e) => return bad(e.to_string()),
        }
    }
    if let Some(extra) = v.get("extra_ini").and_then(|e| e.as_object()) {
        if !owner {
            return err(StatusCode::FORBIDDEN, "only the owner can edit raw ini lines");
        }
        for f in ["GameUserSettings.ini", "Game.ini"] {
            match extra.get(f).and_then(|t| t.as_str()).map(|t| t.replace('\r', "")) {
                Some(t) if !t.trim().is_empty() => {
                    c.extra_ini.insert(f.to_string(), t);
                }
                Some(_) => {
                    c.extra_ini.remove(f);
                }
                None => {}
            }
        }
    }
    if owner {
        if let Some(b) = v.get("friends_can_use_console").and_then(|b| b.as_bool()) {
            c.friends_can_use_console = b;
        }
    }
    if let Err(e) = config::check(&c) {
        return bad(e);
    }
    let old = app.cfg();
    let changes = settings_changes(&old, &c);
    if changes.is_empty() {
        return Json(json!({ "ok": true, "note": "Nothing changed." })).into_response();
    }
    let mut restart_reasons = Vec::new();
    let mut difficulty_changed = false;
    let mut live_mod_maps: Vec<String> = Vec::new();
    let mut live_mod_ids: Vec<u64> = Vec::new();
    if serde_json::to_value(&old.game).unwrap() != serde_json::to_value(&c.game).unwrap() {
        restart_reasons.push("server basics (name/password/ports/tick rate)".into());
    }
    if old.mods != c.mods {
        for m in server::running(&c).await {
            let (active, _started, receipt) = mods::active_mods(&c, &m).await;
            match mods::plan_ids(&active, &c.mods) {
                mods::ModPlan::Nothing => {}
                mods::ModPlan::Add(new_ids) => {
                    if receipt.is_some() {
                        live_mod_maps.push(m);
                        for id in new_ids {
                            if !live_mod_ids.contains(&id) {
                                live_mod_ids.push(id);
                            }
                        }
                    } else {
                        restart_reasons.push(format!("{m}: mods list (needs one handover to enable live mods)"));
                    }
                }
                mods::ModPlan::NeedsRestart(why) => restart_reasons.push(format!("{m}: {why}")),
            }
        }
    }
    if old.maps != c.maps || serde_json::to_value(&old.custom_maps).unwrap() != serde_json::to_value(&c.custom_maps).unwrap() {
        restart_reasons.push("cluster map list".into());
    }
    if old.extra_ini != c.extra_ini {
        restart_reasons.push("raw ini lines".into());
    }
    for k in old.settings.keys().chain(c.settings.keys()).collect::<std::collections::BTreeSet<_>>() {
        if old.settings.get(k) != c.settings.get(k) {
            let name = k.rsplit('|').next().unwrap_or(k);
            if name.eq_ignore_ascii_case("DifficultyOffset") || name.eq_ignore_ascii_case("OverrideOfficialDifficulty") {
                difficulty_changed = true;
            }
            if config::setting_needs_restart(k) {
                restart_reasons.push(name.to_string());
            }
        }
    }
    for m in old.map_settings.keys().chain(c.map_settings.keys()).collect::<std::collections::BTreeSet<_>>() {
        let a = old.map_settings.get(m);
        let b = c.map_settings.get(m);
        if a != b {
            let empty = std::collections::BTreeMap::new();
            let (am, bm) = (a.unwrap_or(&empty), b.unwrap_or(&empty));
            for k in am.keys().chain(bm.keys()).collect::<std::collections::BTreeSet<_>>() {
                if am.get(k) != bm.get(k) {
                    let name = k.rsplit('|').next().unwrap_or(k);
                    if name.eq_ignore_ascii_case("DifficultyOffset") || name.eq_ignore_ascii_case("OverrideOfficialDifficulty") {
                        difficulty_changed = true;
                    }
                    if config::setting_needs_restart(k) {
                        restart_reasons.push(format!("{m}:{name}"));
                    }
                }
            }
        }
    }

    // Staging gate + canary check BEFORE saving panel.json when adding mods live.
    let mut live_mod_order: Vec<(String, bool)> = Vec::new();
    if !live_mod_maps.is_empty() && !live_mod_ids.is_empty() {
        let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
        let gdir = c.gate_dir();
        for &id in &live_mod_ids {
            let id_s = id.to_string();
            let mod_hash = match gate::hash_mod(&mods_dir, &id_s) {
                Ok(h) => h,
                Err(_) => {
                    let msg = format!(
                        "REFUSED: mod {id_s} is not installed and staged yet. Download and verify it on a staging copy with a client connected first: ark stage mod {id_s} --map {}",
                        live_mod_maps[0]
                    );
                    gate::record_live_change(&c, &s.name, &live_mod_maps[0], "gate_refused", &format!("live mount mod {id_s}"), "", "refused", &msg);
                    return err(StatusCode::CONFLICT, msg);
                }
            };
            for m in &live_mod_maps {
                if let Err(e) = gate::check_pass(&gdir, "mod", m, &mod_hash, Some(&id_s)) {
                    gate::record_live_change(&c, &s.name, m, "gate_refused", &format!("live mount mod {id_s}"), &mod_hash, "refused", &e);
                    return err(StatusCode::CONFLICT, e);
                }
            }
        }
        let mut with_counts: Vec<(String, usize)> = Vec::new();
        for m in &live_mod_maps {
            let cnt = server::rcon_with_timeout(&c, m, "ListPlayers", Duration::from_secs(3))
                .await
                .map(|r| arkrcon::parse_players(&r).len())
                .unwrap_or(0);
            with_counts.push((m.clone(), cnt));
        }
        let (empty_maps, pop_maps) = match gate::plan_canary_order(&with_counts, None) {
            Ok(pair) => pair,
            Err(e) => {
                gate::record_live_change(&c, &s.name, &live_mod_maps[0], "gate_refused", "live mount canary check", "", "refused", &e);
                return err(StatusCode::CONFLICT, e);
            }
        };
        live_mod_order = empty_maps
            .into_iter()
            .map(|m| (m, false))
            .chain(pop_maps.into_iter().map(|m| (m, true)))
            .collect();
    }
    if let Err(e) = app.save(c.clone()) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.audit(&s, &format!("changed {}", changes.join("; ")));
    let live = server::apply_live_settings(&c, &s.name, restart_reasons, difficulty_changed).await;
    if !live_mod_order.is_empty() {
        let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
        let first_mod_id = live_mod_ids.first().map(u64::to_string);
        let first_hash = first_mod_id
            .as_deref()
            .and_then(|id| gate::hash_mod(&mods_dir, id).ok())
            .unwrap_or_default();
        let other_mods: Vec<gate::ChangePart> = live_mod_ids
            .iter()
            .skip(1)
            .map(|id| gate::ChangePart { kind: "mod".into(), hash: gate::hash_mod(&mods_dir, &id.to_string()).unwrap_or_default(), mod_id: Some(id.to_string()) })
            .filter(|p| !p.hash.is_empty())
            .collect();
        for (m, has_players) in &live_mod_order {
            if *has_players {
                if let Err(e) = gate::save_world_and_wait(&c, m).await {
                    gate::record_live_change(&c, &s.name, m, "mod", "live mount mod", &first_hash, "refused", &e);
                    continue;
                }
            }
            let _ = gate::snapshot_known_good(&c.gate_dir(), &c.map_dir(m), m, &old.mods.clone(), false);
            let _ = gate::write_pending_change(
                &c.map_dir(m),
                &gate::PendingChange {
                    ts: gate::now_unix(),
                    kind: "mod".into(),
                    what: format!("live mount mods {:?}", live_mod_ids),
                    hash: first_hash.clone(),
                    mod_id: first_mod_id.clone(),
                    by: s.name.clone(),
                    prev_good_dir: gate::good_dir(&c.gate_dir(), m).display().to_string(),
                    hot_swapped: false,
                    also: other_mods.clone(),
                },
            );
            let _ = modinstall::write_live_mods(&c, m, &c.mods.clone());
            let res_tag = if *has_players { "saved_and_applied" } else { "canary_ok" };
            gate::record_live_change(
                &c,
                &s.name,
                m,
                "mod",
                &format!("live mount mods {:?}", live_mod_ids),
                &first_hash,
                res_tag,
                if *has_players { "saved before mount" } else { "empty map canary" },
            );
        }
    }
    let note = if live.maps.is_empty() {
        "Saved. Maps will use these settings when started.".to_string()
    } else if !live.restart_reasons.is_empty() {
        format!("Saved. Switch over running maps for: {}.", live.restart_reasons.join(", "))
    } else if !live_mod_maps.is_empty() {
        format!("Installing mods live on {} running map(s) — no restart needed.", live_mod_maps.len())
    } else if live.maps.iter().any(|m| m.hot_reload_active) {
        format!("Applied live on {} running map(s) — no restart needed.", live.maps.len())
    } else if live.maps.iter().any(|m| m.dynamic_config_ok) {
        "Saved and triggered live dynamic config. One handover activates full instant hot-reload for all remaining settings.".to_string()
    } else {
        "Saved. Running maps will pick up changes after one handover (to load live hot-reload).".to_string()
    };
    Json(json!({ "ok": true, "note": note, "live": live })).into_response()
}

fn settings_changes(old: &Config, new: &Config) -> Vec<String> {
    let mut out = vec![];
    let (og, ng) = (serde_json::to_value(&old.game).unwrap(), serde_json::to_value(&new.game).unwrap());
    for (k, nv) in ng.as_object().into_iter().flatten() {
        if og.get(k) != Some(nv) {
            out.push(if k.contains("password") { k.replace('_', " ") } else { format!("{k} {} → {nv}", og.get(k).unwrap_or(&Value::Null)) });
        }
    }
    let keys: std::collections::BTreeSet<&String> = old.settings.keys().chain(new.settings.keys()).collect();
    for k in keys {
        let (a, b) = (old.settings.get(k), new.settings.get(k));
        if a != b {
            let show = |x: Option<&String>| x.cloned().unwrap_or_else(|| "default".into());
            out.push(format!("{} {} → {}", k.rsplit('|').next().unwrap_or(k), show(a), show(b)));
        }
    }
    for (what, a, b) in [
        ("maps", json!(old.maps), json!(new.maps)),
        ("custom maps", serde_json::to_value(&old.custom_maps).unwrap(), serde_json::to_value(&new.custom_maps).unwrap()),
        ("mods", json!(old.mods), json!(new.mods)),
        ("map overrides", json!(old.map_settings), json!(new.map_settings)),
        ("in-game admins", json!(old.admins), json!(new.admins)),
        ("extra ini lines", json!(old.extra_ini), json!(new.extra_ini)),
        ("friends can use the console", json!(old.friends_can_use_console), json!(new.friends_can_use_console)),
    ] {
        if a != b {
            out.push(if what == "maps" || what == "mods" { format!("{what} → {b}") } else { what.to_string() });
        }
    }
    out
}

pub async fn workshop(State(app): State<Shared>, h: HeaderMap, Json(ids): Json<Vec<String>>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    match steam::workshop_details(ids).await {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
pub struct Search {
    q: String,
}

pub async fn workshop_search(State(app): State<Shared>, h: HeaderMap, Query(s): Query<Search>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    match steam::workshop_search(&s.q).await {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

pub async fn mods_status(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    Json(mods::status(&app.cfg()).await).into_response()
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

#[derive(Deserialize)]
pub struct SaveTemplate {
    name: String,
    #[serde(default)]
    note: String,
    settings: std::collections::BTreeMap<String, String>,
}

pub async fn save_template(State(app): State<Shared>, h: HeaderMap, Json(t): Json<SaveTemplate>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let name: String = t.name.trim().chars().filter(|c| !c.is_control()).take(48).collect();
    if name.is_empty() {
        return err(StatusCode::BAD_REQUEST, "template name can't be empty");
    }
    let note: String = t.note.trim().chars().filter(|c| !c.is_control()).take(160).collect();
    let known: std::collections::HashSet<String> = config::catalog()
        .iter()
        .filter(|x| x.topic != "Panel")
        .map(|x| config::setting_key(&x.file, &x.section, &x.name))
        .collect();
    let mut cleaned = std::collections::BTreeMap::new();
    for (k, v) in t.settings {
        if known.contains(&k) && !v.trim().is_empty() {
            cleaned.insert(k, v.trim().to_string());
        }
    }
    let id = format!("tpl-{}", util::random_token(6));
    let mut c = app.cfg();
    c.templates.retain(|x| !x.name.eq_ignore_ascii_case(&name));
    c.templates.push(Template { id: id.clone(), name: name.clone(), note, settings: cleaned });
    if let Err(e) = app.save(c) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.audit(&s, &format!("saved custom template \"{name}\""));
    Json(json!({ "ok": true, "id": id })).into_response()
}

pub async fn delete_template(State(app): State<Shared>, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mut c = app.cfg();
    let before = c.templates.len();
    c.templates.retain(|x| x.id != id);
    if c.templates.len() == before {
        return err(StatusCode::NOT_FOUND, "template not found");
    }
    if let Err(e) = app.save(c) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.audit(&s, &format!("deleted custom template {id}"));
    Json(json!({ "ok": true })).into_response()
}

/// Loopback-only endpoint read by ARK's `-UseDynamicConfig` (`CustomDynamicConfigUrl`).
pub async fn internal_dynamic_config(State(app): State<Shared>, h: HeaderMap) -> Response {
    if h.get("x-forwarded-for").is_some() {
        return (StatusCode::FORBIDDEN, "loopback only").into_response();
    }
    let body = config::dynamic_config_ini(&app.cfg());
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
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
    let map = if q.map.is_empty() { "TheIsland" } else { q.map.as_str() };
    let lines = bob::answer(&c, map, &q.q);
    Json(json!({ "map": map, "query": q.q, "lines": lines })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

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
            map_dir.join("pending-change.json"),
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

    #[test]
    fn load_map_atlas_returns_none_when_missing_and_merges_creatures_metadata() {
        let dir = std::env::temp_dir().join(format!("ark-panel-atlas-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(load_map_atlas(&dir, "TheIsland", "The Island").unwrap(), None);

        std::fs::write(
            dir.join("map-atlas.json"),
            r#"{"bounds":{"min_x":-400000,"max_x":400000},"species":[{"name":"Rex","count":14},{"name":"UnknownModDino","count":2}]}"#,
        )
        .unwrap();
        let atlas = load_map_atlas(&dir, "TheIsland", "The Island").unwrap().unwrap();
        assert_eq!(atlas["map"], "TheIsland");
        assert_eq!(atlas["title"], "The Island");
        assert_eq!(atlas["bounds"]["min_x"], -400000);
        assert_eq!(atlas["species"][0]["diet"], "carnivore");
        assert_eq!(atlas["species"][0]["rideable"], true);
        assert_eq!(atlas["species"][0]["count"], 14);
        assert_eq!(atlas["species"][1]["name"], "UnknownModDino");
        assert!(atlas["species"][1].get("diet").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
