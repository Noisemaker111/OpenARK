//! Cluster settings view and apply (live settings + live mod mounts), custom templates, and the
//! loopback dynamic-config route. The website reaches these through `api` commands.
use crate::api::{ApiError, CmdResult, Ctx};
use crate::auth::password_login_allowed;
use crate::config::{self, Config, Template};
use crate::gate;
use crate::modinstall;
use crate::mods;
use crate::server;
use crate::state::{Shared, installed_maps};
use crate::util;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

/// Every catalog key the Settings page may set (`file|section|name`).
pub fn known_setting_keys() -> std::collections::HashSet<String> {
    config::catalog().iter().filter(|x| x.topic != "Panel").map(|x| config::setting_key(&x.file, &x.section, &x.name)).collect()
}

/// Settings that point the server at a web address it obeys: one of them lists the in-game
/// admins, so changing them is an Owner's job.
fn owner_only_settings(c: &Config) -> Vec<(String, String)> {
    let guarded = |k: &str| {
        let name = k.rsplit('|').next().unwrap_or(k).to_ascii_lowercase();
        name.ends_with("url") || name == "updateallowedcheatersinterval"
    };
    let cluster = c.settings.iter().map(|(k, v)| (k.clone(), v.clone()));
    let per_map = c.map_settings.iter().flat_map(|(m, s)| s.iter().map(move |(k, v)| (format!("{m}|{k}"), v.clone())));
    cluster.chain(per_map).filter(|(k, _)| guarded(k)).collect()
}

/// Saves (or replaces, by name) a custom settings template.
pub fn save_template(ctx: &Ctx, name: &str, note: &str, settings: BTreeMap<String, String>) -> CmdResult {
    let name: String = name.trim().chars().filter(|c| !c.is_control()).take(48).collect();
    if name.is_empty() {
        return Err(ApiError::bad("template name can't be empty"));
    }
    let note: String = note.trim().chars().filter(|c| !c.is_control()).take(160).collect();
    let known = known_setting_keys();
    let cleaned: BTreeMap<String, String> = settings.into_iter().filter(|(k, v)| known.contains(k) && !v.trim().is_empty()).map(|(k, v)| (k, v.trim().to_string())).collect();
    let id = format!("tpl-{}", util::random_token(6));
    let mut c = ctx.cfg();
    c.templates.retain(|x| !x.name.eq_ignore_ascii_case(&name));
    c.templates.push(Template { id: id.clone(), name: name.clone(), note, settings: cleaned });
    ctx.app.save(c).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    ctx.audit(&format!("saved custom template \"{name}\""));
    Ok(json!({ "ok": true, "id": id }))
}

pub fn delete_template(ctx: &Ctx, id: &str) -> CmdResult {
    let mut c = ctx.cfg();
    let before = c.templates.len();
    c.templates.retain(|x| x.id != id);
    if c.templates.len() == before {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "template not found"));
    }
    ctx.app.save(c).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    ctx.audit(&format!("deleted custom template {id}"));
    Ok(json!({ "ok": true }))
}

/// Everything the Settings page shows (`settings get`); owner-only fields are null for friends.
pub async fn settings_view(ctx: &Ctx) -> Value {
    let app = &ctx.app;
    let c = app.cfg();
    let owner = ctx.owner();
    let mut g = serde_json::to_value(&c.game).unwrap();
    if !owner {
        g["admin_password"] = Value::Null;
        if !crate::people::kept_friend(&c, &ctx.who) {
            g["server_password"] = Value::Null;
        }
        g["extra_args"] = Value::Null;
    }
    let c2 = c.clone();
    let installed = tokio::task::spawn_blocking(move || installed_maps(&c2)).await.unwrap_or_default();
    json!({
        "game": g,
        "friends_can_use_console": c.friends_can_use_console,
        "google_enabled": app.google.is_some(),
        "allow_password_login": password_login_allowed(app, &c),
        "owner_emails": if owner { json!(c.owner_emails) } else { Value::Null },
        "friend_emails": if owner { json!(c.friend_emails) } else { Value::Null },
        "templates": c.templates,
        "official_maps": config::MAPS.iter().map(|(m, t)| json!({ "map": m, "title": t, "installed": installed.contains(m), "on": c.maps.iter().any(|x| x == m) })).collect::<Vec<_>>(),
        "custom_maps": c.custom_maps,
        "mods": c.mods,
        "hide_vanilla_reusable_engrams": c.hide_vanilla_reusable_engrams,
        "admins": c.admins,
        "settings": c.settings,
        "map_settings": c.map_settings,
        "extra_ini": if owner { serde_json::to_value(&c.extra_ini).unwrap() } else { Value::Null },
        "catalog": serde_json::from_str::<Vec<Value>>(config::CATALOG).unwrap().into_iter().filter(|s| s["topic"] != "Panel").collect::<Vec<_>>(),
    })
}

/// Applies a Settings patch (the website's Save, `settings set/put`, `mods add/remove`):
/// writes the config, ini files and `live-settings.kv`, mounts/unmounts mods live, and says
/// which running maps need a handover. `dry_run` stops before any change and returns the plan.
pub async fn apply_settings(ctx: &Ctx, v: &Value, dry_run: bool) -> CmdResult {
    let (app, s) = (&ctx.app, &ctx.who);
    let owner = ctx.owner();
    let mut c = app.cfg();
    let bad = |e: String| Err(ApiError::bad(e));
    if let Some(new) = v.get("game").and_then(|g| g.as_object()) {
        let mut g = serde_json::to_value(&c.game).unwrap();
        for (k, val) in new {
            if !owner && k == "server_password" && !crate::people::kept_friend(&c, &ctx.who) {
                // Their page never received it, so a blank one means "leave it".
                if val.as_str().is_some_and(|v| !v.is_empty() && v != c.game.server_password) {
                    return Err(ApiError::new(StatusCode::FORBIDDEN, "only an Owner can change the join password"));
                }
                continue;
            }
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
    let known = known_setting_keys();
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
    if let Some(b) = v.get("hide_vanilla_reusable_engrams").and_then(|b| b.as_bool()) {
        c.hide_vanilla_reusable_engrams = b;
    }
    if let Some(admins) = list("admins") {
        if !owner && admins != c.admins {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "only an Owner can change who is an in-game admin"));
        }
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
            return Err(ApiError::new(StatusCode::FORBIDDEN, "only the owner can edit raw ini lines"));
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
    if !owner && owner_only_settings(&c) != owner_only_settings(&app.cfg()) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "only an Owner can change the server's download addresses"));
    }
    if let Err(e) = config::check(&c) {
        return bad(e);
    }
    let old = app.cfg();
    let changes = settings_changes(&old, &c);
    if changes.is_empty() {
        return Ok(json!({ "ok": true, "dry_run": dry_run, "changes": changes, "note": "Nothing changed." }));
    }
    let mut restart_reasons = Vec::new();
    let mut difficulty_changed = false;
    let mut mod_plan = mods::LiveModUpdatePlan::default();
    if serde_json::to_value(&old.game).unwrap() != serde_json::to_value(&c.game).unwrap() {
        restart_reasons.push("server basics (name/password/ports/tick rate)".into());
    }
    if old.mods != c.mods {
        let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
        let mut running_states: Vec<(String, Vec<String>, bool)> = Vec::new();
        for m in server::running(&c).await {
            let (active, _started, receipt) = mods::active_mods(&c, &m).await;
            running_states.push((m, active, receipt.is_some()));
        }
        mod_plan = mods::plan_live_mod_updates(&running_states, &c.mods, Some(&mods_dir));
        restart_reasons.extend(mod_plan.restart_reasons.iter().cloned());
    }
    if old.hide_vanilla_reusable_engrams != c.hide_vanilla_reusable_engrams
        && c.mods.iter().any(|m| m == config::LETHALS_REUSABLES_MOD_ID)
    {
        restart_reasons.push("hide vanilla reusable engrams (Game.ini)".into());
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
    if dry_run {
        let running = server::running(&c).await;
        return Ok(json!({
            "ok": true,
            "dry_run": true,
            "changes": changes,
            "running_maps": running,
            "live": restart_reasons.is_empty(),
            "restart_reasons": restart_reasons,
            "difficulty_changed": difficulty_changed,
            "mods": {
                "mount_live": mod_plan.live_mod_ids,
                "mount_maps": mod_plan.live_mod_maps,
                "remove_live": mod_plan.live_disable_ids,
                "remove_maps": mod_plan.live_disable_maps,
            },
            "note": if running.is_empty() {
                "Dry run, nothing saved. No map runs: maps would use this when started.".to_string()
            } else if restart_reasons.is_empty() {
                format!("Dry run, nothing saved. Would apply live on {} running map(s), no restart.", running.len())
            } else {
                format!("Dry run, nothing saved. Running maps would need a handover for: {}.", restart_reasons.join(", "))
            },
        }));
    }

    // Download any newly added mods BEFORE staging gate check so zero-restart live adds
    // (including simultaneous remove + add) unpack `<id>.mod` onto the server automatically.
    let mut live_mod_order: Vec<(String, bool)> = Vec::new();
    if mod_plan.needs_download() {
        if let Err(e) = modinstall::ensure_installed(&c, &mod_plan.live_mod_ids).await {
            let msg = format!("failed to download added mod(s) {:?}: {e}", mod_plan.live_mod_ids);
            gate::record_live_change(&c, &s.name, &mod_plan.live_mod_maps[0], "mod", "live mod download", "", "failed", &msg);
            return Err(ApiError::new(StatusCode::BAD_GATEWAY, msg));
        }
        let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
        let gdir = c.gate_dir();
        let c_stage = c.clone();
        let who_stage = s.name.clone();
        let stage_res = ensure_mods_staged_with(
            &gdir,
            &mods_dir,
            &mod_plan.live_mod_ids,
            &mod_plan.live_mod_maps,
            move |id_s, maps| {
                let c_inner = c_stage.clone();
                let by_inner = who_stage.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        gate::stage_mod_live(&c_inner, &id_s, &maps, &by_inner).map(|_| ())
                    })
                    .await
                    .map_err(|e| format!("auto-stage task panicked: {e}"))?
                }
            },
        )
        .await;
        if let Err(fail) = stage_res {
            gate::record_live_change(
                &c,
                &s.name,
                &fail.map,
                "gate_refused",
                &format!("live mount mods {:?}", mod_plan.live_mod_ids),
                &fail.hash,
                "refused",
                &fail.message,
            );
            return Err(ApiError::new(fail.status, fail.message));
        }
        let mut with_counts: Vec<(String, usize)> = Vec::new();
        for m in &mod_plan.live_mod_maps {
            let cnt = server::rcon_with_timeout(&c, m, "ListPlayers", Duration::from_secs(3))
                .await
                .map(|r| arkrcon::parse_players(&r).len())
                .unwrap_or(0);
            with_counts.push((m.clone(), cnt));
        }
        let (empty_maps, pop_maps) = match gate::plan_canary_order(&with_counts, None) {
            Ok(pair) => pair,
            Err(e) => {
                gate::record_live_change(&c, &s.name, &mod_plan.live_mod_maps[0], "gate_refused", "live mount canary check", "", "refused", &e);
                return Err(ApiError::new(StatusCode::CONFLICT, e));
            }
        };
        live_mod_order = empty_maps
            .into_iter()
            .map(|m| (m, false))
            .chain(pop_maps.into_iter().map(|m| (m, true)))
            .collect();
    }
    if let Err(e) = app.save(c.clone()) {
        return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e));
    }
    app.audit(&s, &format!("changed {}", changes.join("; ")));
    let structured_changes = crate::settings_history::diff_settings(&old, &c);
    let live = server::apply_live_settings(&c, &s.name, restart_reasons, difficulty_changed).await;
    if !live_mod_order.is_empty() {
        let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
        let first_mod_id = mod_plan.live_mod_ids.first().map(u64::to_string);
        let first_hash = first_mod_id
            .as_deref()
            .and_then(|id| gate::hash_mod(&mods_dir, id).ok())
            .unwrap_or_default();
        let other_mods: Vec<gate::ChangePart> = mod_plan
            .live_mod_ids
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
            let _ = server::backup_map_fast(&c, m, "pre-mod").await;
            let _ = gate::snapshot_known_good(&c.gate_dir(), &c.map_dir(m), m, &old.mods.clone(), false);
            let _ = gate::write_pending_change(
                &c.map_dir(m),
                &gate::PendingChange {
                    ts: gate::now_unix(),
                    kind: "mod".into(),
                    what: format!("live mount mods {:?}", mod_plan.live_mod_ids),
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
                &format!("live mount mods {:?}", mod_plan.live_mod_ids),
                &first_hash,
                res_tag,
                if *has_players { "saved before mount" } else { "empty map canary" },
            );
        }
    }
    if !mod_plan.live_disable_maps.is_empty() {
        for m in &mod_plan.live_disable_maps {
            let already_wrote = live_mod_order.iter().any(|(added_map, _)| added_map == m);
            if !already_wrote {
                let has_players = server::rcon_with_timeout(&c, m, "ListPlayers", Duration::from_secs(3))
                    .await
                    .map(|r| !arkrcon::parse_players(&r).is_empty())
                    .unwrap_or(false);
                if has_players {
                    if let Err(e) = gate::save_world_and_wait(&c, m).await {
                        gate::record_live_change(
                            &c,
                            &s.name,
                            m,
                            "mod_disable",
                            &format!("live disable mods {:?}", mod_plan.live_disable_ids),
                            "",
                            "refused",
                            &e,
                        );
                        continue;
                    }
                }
                let _ = server::backup_map_fast(&c, m, "pre-mod").await;
                let _ = modinstall::write_live_mods(&c, m, &c.mods);
            }
            gate::record_live_change(
                &c,
                &s.name,
                m,
                "mod_disable",
                &format!("live disable mods {:?}", mod_plan.live_disable_ids),
                "",
                "applied",
                if already_wrote {
                    "zero-restart simultaneous live mod removal + mount"
                } else {
                    "zero-restart live mod removal"
                },
            );
        }
    }
    let live_mod_total = mod_plan.maps_needing_live_write().len();
    let note = if live.maps.is_empty() {
        "Saved. Maps will use these settings when started.".to_string()
    } else if !live.restart_reasons.is_empty() {
        format!("Saved. Switch over running maps for: {}.", live.restart_reasons.join(", "))
    } else if !mod_plan.live_disable_maps.is_empty() && mod_plan.live_mod_maps.is_empty() {
        format!("Removing mods live on {} running map(s) — zero-restart, no disconnect.", mod_plan.live_disable_maps.len())
    } else if !mod_plan.live_disable_maps.is_empty() && !mod_plan.live_mod_maps.is_empty() {
        format!("Updating mods live on {live_mod_total} running map(s) — no restart needed.")
    } else if !mod_plan.live_mod_maps.is_empty() {
        format!("Installing mods live on {} running map(s) — no restart needed.", mod_plan.live_mod_maps.len())
    } else if live.maps.iter().any(|m| m.hot_reload_active) {
        format!("Applied live on {} running map(s) — no restart needed.", live.maps.len())
    } else if live.maps.iter().any(|m| m.dynamic_config_ok) {
        "Saved and triggered live dynamic config. One handover activates full instant hot-reload for all remaining settings.".to_string()
    } else {
        "Saved. Running maps will pick up changes after one handover (to load live hot-reload).".to_string()
    };
    let live_map_names: Vec<String> = live.maps.iter().map(|m| m.map.clone()).collect();
    let history_entry = crate::settings_history::record(&c.ark_dir, &s.name, live_map_names, structured_changes, &note);
    Ok(json!({ "ok": true, "changes": changes, "note": note, "live": live, "history_id": history_entry.map(|e| e.id) }))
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
        ("hide vanilla reusable engrams", json!(old.hide_vanilla_reusable_engrams), json!(new.hide_vanilla_reusable_engrams)),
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

/// Loopback-only endpoint read by ARK's `-UseDynamicConfig` (`CustomDynamicConfigUrl`).
pub async fn internal_dynamic_config(State(app): State<Shared>, h: HeaderMap) -> Response {
    if h.get("x-forwarded-for").is_some() {
        return (StatusCode::FORBIDDEN, "loopback only").into_response();
    }
    let body = config::dynamic_config_ini(&app.cfg());
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ModStageFailure {
    status: StatusCode,
    map: String,
    hash: String,
    message: String,
}

/// Verifies every newly added mod in `mod_ids` has a valid staging pass for every map in
/// `target_maps`. When an unpacked mod is NOT explicitly blocked in the gate blocklist and
/// only lacks a staging pass, invokes `stage_fn` to auto-stage it on the resident staging
/// testmap and then re-verifies every target map before any live map can be touched.
///
/// Fails closed if the mod is missing on disk, explicitly blocked (known crasher), fails
/// staging, or still lacks a valid recorded pass after staging.
async fn ensure_mods_staged_with<F, Fut>(
    gdir: &std::path::Path,
    mods_dir: &std::path::Path,
    mod_ids: &[u64],
    target_maps: &[String],
    mut stage_fn: F,
) -> Result<Vec<(u64, String, bool)>, ModStageFailure>
where
    F: FnMut(String, Vec<String>) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let fallback_map = target_maps
        .first()
        .cloned()
        .unwrap_or_else(|| "TheIsland".to_string());
    let mut results = Vec::with_capacity(mod_ids.len());

    for &id in mod_ids {
        let id_s = id.to_string();
        let mod_hash = match gate::hash_mod(mods_dir, &id_s) {
            Ok(h) => h,
            Err(_) => {
                return Err(ModStageFailure {
                    status: StatusCode::CONFLICT,
                    map: fallback_map.clone(),
                    hash: String::new(),
                    message: format!(
                        "REFUSED: mod {id_s} is not installed and staged yet. Download and verify it on a staging copy with a client connected first: ark stage mod {id_s} --map {fallback_map}"
                    ),
                });
            }
        };

        // Explicitly blocked mods (known crashers) ALWAYS fail closed without touching staging.
        if let Some(blk) = gate::check_blocked(gdir, &mod_hash) {
            return Err(ModStageFailure {
                status: StatusCode::CONFLICT,
                map: fallback_map.clone(),
                hash: mod_hash.clone(),
                message: format!(
                    "REFUSED: mod {id_s} ({}) is BLOCKED (crashed {} after {}s: {}). Fix the issue and pass staging with a new build.",
                    gate::short_hash(&mod_hash),
                    blk.map,
                    blk.crash_uptime_s,
                    blk.reason
                ),
            });
        }

        let mut missing_maps: Vec<String> = Vec::new();
        for m in target_maps {
            if gate::check_pass(gdir, "mod", m, &mod_hash, Some(&id_s)).is_err() {
                missing_maps.push(m.clone());
            }
        }

        let mut auto_staged = false;
        if !missing_maps.is_empty() {
            if let Err(e) = stage_fn(id_s.clone(), target_maps.to_vec()).await {
                return Err(ModStageFailure {
                    status: StatusCode::CONFLICT,
                    map: missing_maps[0].clone(),
                    hash: mod_hash,
                    message: format!(
                        "REFUSED: auto-staging mod {id_s} failed (live maps untouched): {e}"
                    ),
                });
            }
            for m in target_maps {
                if let Err(e) = gate::check_pass(gdir, "mod", m, &mod_hash, Some(&id_s)) {
                    return Err(ModStageFailure {
                        status: StatusCode::CONFLICT,
                        map: m.clone(),
                        hash: mod_hash,
                        message: e,
                    });
                }
            }
            auto_staged = true;
        }
        results.push((id, mod_hash, auto_staged));
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::store::{PassRecord, block_artifact, record_pass};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    fn make_tmp_root(tag: &str) -> PathBuf {
        let ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("ark-settings-{tag}-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn seed_unpacked_mod(mods_dir: &std::path::Path, id: &str, payload: &[u8]) -> String {
        std::fs::create_dir_all(mods_dir.join(id)).unwrap();
        std::fs::write(mods_dir.join(format!("{id}.mod")), payload).unwrap();
        std::fs::write(mods_dir.join(id).join("mod.info"), b"TestMod\0").unwrap();
        gate::hash_mod(mods_dir, id).unwrap()
    }

    fn write_valid_mod_passes(gdir: &std::path::Path, mod_id: &str, hash: &str, maps: &[String]) {
        for m in maps {
            record_pass(
                gdir,
                &PassRecord {
                    kind: "mod".into(),
                    map: m.clone(),
                    hash: hash.to_string(),
                    mod_id: Some(mod_id.to_string()),
                    client_connected: true,
                    save_copied: true,
                    testmap: "stage-theisland".into(),
                    passed_at: 1_700_000_000,
                    by: "Jon".into(),
                    detail: "auto-staged via arkswarm".into(),
                    client_kind: "swarm".into(),
                },
            )
            .unwrap();
        }
    }

    #[tokio::test]
    async fn auto_stages_unblocked_unstaged_mod_and_skips_already_staged() {
        let root = make_tmp_root("auto-stage-ok");
        let gdir = root.join("gate");
        let mods_dir = root.join("mods");
        let hash = seed_unpacked_mod(&mods_dir, "761535755", b"ultra-stacks-v1");
        let maps = vec!["TheIsland".to_string(), "Ragnarok".to_string()];

        let calls: Arc<Mutex<Vec<(String, Vec<String>)>>> = Arc::new(Mutex::new(Vec::new()));
        let calls_c = calls.clone();
        let gdir_c = gdir.clone();
        let hash_c = hash.clone();

        let res = ensure_mods_staged_with(&gdir, &mods_dir, &[761535755], &maps, move |id, target_maps| {
            let calls = calls_c.clone();
            let gdir = gdir_c.clone();
            let hash = hash_c.clone();
            async move {
                calls.lock().unwrap().push((id.clone(), target_maps.clone()));
                write_valid_mod_passes(&gdir, &id, &hash, &target_maps);
                Ok(())
            }
        })
        .await
        .expect("unstaged unblocked mod should auto-stage and pass");

        assert_eq!(res, vec![(761535755, hash.clone(), true)]);
        assert_eq!(calls.lock().unwrap().len(), 1);
        assert_eq!(calls.lock().unwrap()[0].0, "761535755");
        assert_eq!(calls.lock().unwrap()[0].1, maps);

        // Second call now sees valid passes for all maps and must NOT invoke stage_fn again.
        let calls2 = calls.clone();
        let res2 = ensure_mods_staged_with(&gdir, &mods_dir, &[761535755], &maps, move |id, target_maps| {
            let calls = calls2.clone();
            async move {
                calls.lock().unwrap().push((id, target_maps));
                Ok(())
            }
        })
        .await
        .expect("already-staged mod should pass immediately");

        assert_eq!(res2, vec![(761535755, hash, false)]);
        assert_eq!(calls.lock().unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn blocked_mod_still_fails_closed_without_invoking_auto_stage() {
        let root = make_tmp_root("auto-stage-blocked");
        let gdir = root.join("gate");
        let mods_dir = root.join("mods");
        let hash = seed_unpacked_mod(&mods_dir, "569786012", b"crashing-mod-bytes");
        block_artifact(&gdir, "mod", &hash, "TheIsland", "Signal 11 on mount", 4).unwrap();
        let maps = vec!["TheIsland".to_string(), "Gen2".to_string()];

        let called = Arc::new(Mutex::new(false));
        let called_c = called.clone();
        let err = ensure_mods_staged_with(&gdir, &mods_dir, &[569786012], &maps, move |_, _| {
            let called = called_c.clone();
            async move {
                *called.lock().unwrap() = true;
                Ok(())
            }
        })
        .await
        .unwrap_err();

        assert_eq!(err.status, StatusCode::CONFLICT);
        assert!(err.message.contains("BLOCKED"), "{}", err.message);
        assert!(err.message.contains("Signal 11 on mount"), "{}", err.message);
        assert!(!*called.lock().unwrap(), "blocked mod must never trigger auto-stage");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn staging_failure_or_missing_pass_fails_closed_without_touching_live_maps() {
        let root = make_tmp_root("auto-stage-fail");
        let gdir = root.join("gate");
        let mods_dir = root.join("mods");
        let hash = seed_unpacked_mod(&mods_dir, "569786012", b"bad-mod-v2");
        let maps = vec!["TheIsland".to_string(), "Ragnarok".to_string()];

        // Case 1: staging itself fails (e.g. stage-theisland crashed or arkswarm failed).
        let err = ensure_mods_staged_with(&gdir, &mods_dir, &[569786012], &maps, |_, _| async {
            Err("STAGING CRASH: stage-theisland died mounting mod 569786012".into())
        })
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert!(err.message.contains("live maps untouched"), "{}", err.message);
        assert!(err.message.contains("STAGING CRASH"), "{}", err.message);
        assert!(gate::check_pass(&gdir, "mod", "TheIsland", &hash, Some("569786012")).is_err());

        // Case 2: stage_fn returns Ok(()) without recording valid passes -> still fails closed!
        let err2 = ensure_mods_staged_with(&gdir, &mods_dir, &[569786012], &maps, |_, _| async {
            Ok(())
        })
        .await
        .unwrap_err();
        assert_eq!(err2.status, StatusCode::CONFLICT);
        assert!(err2.message.contains("REFUSED"), "{}", err2.message);

        let _ = std::fs::remove_dir_all(&root);
    }
}
