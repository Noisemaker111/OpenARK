//! Cluster settings GET/PUT, live settings/mod apply, custom templates, Steam Workshop lookup, and loopback dynamic-config routes.
use crate::auth::{Role, password_login_allowed};
use crate::config::{self, Config, Template};
use crate::gate;
use crate::modinstall;
use crate::mods;
use crate::server;
use crate::state::{Shared, err, installed_maps};
use crate::steam;
use crate::util;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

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
    let mut live_disable_maps: Vec<String> = Vec::new();
    let mut live_disable_ids: Vec<u64> = Vec::new();
    if serde_json::to_value(&old.game).unwrap() != serde_json::to_value(&c.game).unwrap() {
        restart_reasons.push("server basics (name/password/ports/tick rate)".into());
    }
    if old.mods != c.mods {
        let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
        for m in server::running(&c).await {
            let (active, _started, receipt) = mods::active_mods(&c, &m).await;
            match mods::plan_ids_with_mods_dir(&active, &c.mods, Some(&mods_dir)) {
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
                mods::ModPlan::Disable(gone_ids) => {
                    if receipt.is_some() {
                        live_disable_maps.push(m);
                        for id in gone_ids {
                            if !live_disable_ids.contains(&id) {
                                live_disable_ids.push(id);
                            }
                        }
                    } else {
                        restart_reasons.push(format!("{m}: mod removal (needs one handover to enable live mods)"));
                    }
                }
                mods::ModPlan::AddAndDisable { add, disable } => {
                    if receipt.is_some() {
                        live_mod_maps.push(m.clone());
                        live_disable_maps.push(m);
                        for id in add {
                            if !live_mod_ids.contains(&id) {
                                live_mod_ids.push(id);
                            }
                        }
                        for id in disable {
                            if !live_disable_ids.contains(&id) {
                                live_disable_ids.push(id);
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
    if !live_disable_maps.is_empty() {
        for m in &live_disable_maps {
            if live_mod_order.iter().any(|(added_map, _)| added_map == m) {
                continue;
            }
            let _ = modinstall::write_live_mods(&c, m, &c.mods);
            gate::record_live_change(
                &c,
                &s.name,
                m,
                "mod_disable",
                &format!("live disable mods {:?}", live_disable_ids),
                "",
                "applied",
                "zero-restart live mod removal",
            );
        }
    }
    let note = if live.maps.is_empty() {
        "Saved. Maps will use these settings when started.".to_string()
    } else if !live.restart_reasons.is_empty() {
        format!("Saved. Switch over running maps for: {}.", live.restart_reasons.join(", "))
    } else if !live_disable_maps.is_empty() && live_mod_maps.is_empty() {
        format!("Removing mods live on {} running map(s) — zero-restart, no disconnect.", live_disable_maps.len())
    } else if !live_disable_maps.is_empty() && !live_mod_maps.is_empty() {
        format!("Updating mods live on {} running map(s) — no restart needed.", live_mod_maps.len().max(live_disable_maps.len()))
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
