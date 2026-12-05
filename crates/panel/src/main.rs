//! ark: the website for running an ARK: Survival Evolved cluster, and the command that
//! does the same from a shell on the box (`cli.rs`).
//!
//! ```text
//! ark init <ark dir> <public host>   write panel.json with fresh passwords
//! ark serve                          run the website
//! ark help                           everything else
//! ```
//! `ARK_CONFIG` names panel.json (default `/srv/ark/panel.json`).
//!
//! People sign in with their name and one of two passwords: the owner's, or the one
//! shared with friends. Everything anyone does is written to audit.log with their name.
mod cli;
mod config;
mod server;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use config::Config;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
enum Role {
    Owner,
    Friend,
}

/// A signed-in browser. Kept in sessions.json so a website restart (every deploy)
/// signs nobody out.
#[derive(Clone, Serialize, Deserialize)]
struct Session {
    name: String,
    role: Role,
    /// Unix seconds; a session lasts 30 days from sign-in, like its cookie.
    since: u64,
}

const SESSION_SECS: u64 = 30 * 86400;

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

struct App {
    path: PathBuf,
    /// Lets the `ark` command on the box act as the owner (`/srv/ark/.token`, readable
    /// only by the ark user).
    token: String,
    cfg: RwLock<Config>,
    sessions: Mutex<HashMap<String, Session>>,
    /// Failed sign-ins per address: (count, first failure). Ten wrong passwords lock
    /// that address out for ten minutes, so the password can't be guessed by brute force.
    failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
}

type Shared = Arc<App>;

/// UTC time as `YYYYMMDD-HHMMSS`, for file names.
pub fn stamp() -> String {
    let s = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let (days, rem) = (s.div_euclid(86400), s.rem_euclid(86400));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}{m:02}{d:02}-{:02}{:02}{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn random_token(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Easy to read aloud and type on a phone: four groups of lowercase letters and digits.
fn random_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.chunks(4).map(|c| c.iter().map(|x| ALPHABET[*x as usize % ALPHABET.len()] as char).collect::<String>()).collect::<Vec<_>>().join("-")
}

fn hash(pw: &str) -> String {
    let salt = SaltString::generate(&mut argon2::password_hash::rand_core::OsRng);
    argon2::Argon2::default().hash_password(pw.as_bytes(), &salt).unwrap().to_string()
}

fn verify(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| argon2::Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

impl App {
    fn cfg(&self) -> Config {
        self.cfg.read().unwrap().clone()
    }

    fn save(&self, c: Config) -> Result<(), String> {
        c.save(&self.path)?;
        *self.cfg.write().unwrap() = c;
        Ok(())
    }

    fn audit(&self, s: &Session, action: &str) {
        use std::io::Write;
        let who = if s.role == Role::Owner { "owner" } else { "friend" };
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.cfg().audit_log()) {
            let _ = writeln!(f, "{}\t{}\t{who}\t{action}", stamp(), s.name);
        }
    }

    /// The signed-in person for this request. Changing requests must also carry the
    /// `X-Ark-Panel` header, which a form or link on another site can't add.
    fn session(&self, h: &HeaderMap, changing: bool) -> Result<Session, Response> {
        let bearer = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        if bearer.is_some_and(|t| !self.token.is_empty() && t == self.token) {
            return Ok(Session { name: "ark command".into(), role: Role::Owner, since: now_secs() });
        }
        if changing && h.get("x-ark-panel").is_none() {
            return Err(err(StatusCode::FORBIDDEN, "missing X-Ark-Panel header"));
        }
        let token = session_token(h);
        match self.sessions.lock().unwrap().get(&token) {
            Some(s) if now_secs() < s.since + SESSION_SECS => Ok(s.clone()),
            _ => Err(err(StatusCode::UNAUTHORIZED, "sign in first")),
        }
    }

    /// Changes the signed-in browsers and writes them to sessions.json (mode 600).
    fn edit_sessions(&self, f: impl FnOnce(&mut HashMap<String, Session>)) {
        let mut sessions = self.sessions.lock().unwrap();
        f(&mut sessions);
        let now = now_secs();
        sessions.retain(|_, s| now < s.since + SESSION_SECS);
        let path = self.cfg().ark_dir.join("sessions.json");
        let _ = write_private(&path, &serde_json::to_string(&*sessions).unwrap_or_default());
    }
}

fn session_token(h: &HeaderMap) -> String {
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| kv.trim().strip_prefix("ark_session="))
        .unwrap_or("")
        .to_string()
}

fn owner_only(s: &Session) -> Result<(), Response> {
    if s.role == Role::Owner { Ok(()) } else { Err(err(StatusCode::FORBIDDEN, "only the owner can do that")) }
}

/// The caller's address: Caddy's X-Forwarded-For when the request came through it.
fn client_ip(h: &HeaderMap) -> IpAddr {
    h.get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(IpAddr::from([127, 0, 0, 1]))
}

#[derive(Deserialize)]
struct Login {
    name: String,
    password: String,
}

async fn login(State(app): State<Shared>, h: HeaderMap, Json(l): Json<Login>) -> Response {
    let ip = client_ip(&h);
    {
        let mut f = app.failures.lock().unwrap();
        f.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(600));
        if f.get(&ip).is_some_and(|(n, _)| *n >= 10) {
            return err(StatusCode::TOO_MANY_REQUESTS, "too many wrong passwords; try again in 10 minutes");
        }
    }
    let name: String = l.name.trim().chars().filter(|c| !c.is_control()).take(32).collect();
    if name.is_empty() {
        return err(StatusCode::BAD_REQUEST, "type your name");
    }
    let c = app.cfg();
    let role = if verify(&l.password, &c.owner_password) {
        Role::Owner
    } else if verify(&l.password, &c.friend_password) {
        Role::Friend
    } else {
        app.failures.lock().unwrap().entry(ip).or_insert((0, Instant::now())).0 += 1;
        return err(StatusCode::UNAUTHORIZED, "wrong password");
    };
    let token = random_token(32);
    let s = Session { name, role, since: now_secs() };
    app.audit(&s, "signed in");
    app.edit_sessions(|m| {
        m.insert(token.clone(), s);
    });
    let cookie = format!("ark_session={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={}", 30 * 86400);
    ([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response()
}

async fn logout(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Ok(s) = app.session(&h, true) {
        app.audit(&s, "signed out");
        app.edit_sessions(|m| {
            m.remove(&session_token(&h));
        });
    }
    ([(header::SET_COOKIE, "ark_session=; Path=/; Max-Age=0")], Json(json!({ "ok": true }))).into_response()
}

/// Official maps the install can load: a map counts only when its .umap file is there.
fn installed_maps(c: &Config) -> Vec<&'static str> {
    let mut found = std::collections::HashSet::new();
    let mut stack = vec![c.server_dir().join("ShooterGame/Content")];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "umap") {
                if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                    found.insert(stem.to_string());
                }
            }
        }
    }
    config::MAPS.iter().map(|(m, _)| *m).filter(|m| found.contains(*m)).collect()
}

async fn status(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.session(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let c = app.cfg();
    let mut maps = vec![];
    for m in c.cluster_maps() {
        let unit = c.unit(&m.map);
        let active = server::is_active(&unit).await;
        let stats = if active { server::unit_stats(&unit).await } else { None };
        let (state, players) = if !active {
            ("stopped", vec![])
        } else {
            match server::rcon(&c, &m.map, "ListPlayers").await {
                Ok(r) => ("online", arkrcon::parse_players(&r)),
                Err(_) => ("starting", vec![]),
            }
        };
        let (port, query, _) = config::ports(&c.game, m.index);
        maps.push(json!({
            "map": m.map,
            "title": m.title,
            "custom": m.mod_id.is_some(),
            "state": state,
            "stats": stats,
            "players": players.iter().map(|(n, id)| json!({ "name": n, "id": id })).collect::<Vec<_>>(),
            "address": format!("{}:{port}", c.public_host),
            "steam": format!("steam://connect/{}:{query}", c.public_host),
        }));
    }
    let jobs = server::JOBS.lock().unwrap().clone();
    Json(json!({
        "me": { "name": s.name, "owner": s.role == Role::Owner, "console": s.role == Role::Owner || c.friends_can_use_console },
        "installed": c.server_exe().exists(),
        "maps": maps,
        "join": { "password": c.game.server_password, "name": c.game.session_name },
        "jobs": jobs,
    }))
    .into_response()
}

/// Starts a long job on its own task, for one map or (`map` None) the whole cluster; the
/// page and the ark command follow it through /api/status.
fn spawn_job<F>(app: &Shared, s: &Session, name: &str, map: Option<&str>, f: impl FnOnce(Config) -> F + Send + 'static) -> Response
where
    F: std::future::Future<Output = Result<(), String>> + Send + 'static,
{
    let id = match server::begin_job(name, &s.name, map) {
        Ok(id) => id,
        Err(e) => return err(StatusCode::CONFLICT, e),
    };
    app.audit(s, name);
    let c = app.cfg();
    tokio::spawn(server::JOB_ID.scope(id, async move {
        let r = f(c).await;
        server::end_job(id, &r);
    }));
    Json(json!({ "ok": true, "job": id })).into_response()
}

/// Start, stop, restart or save one map.
async fn map_action(State(app): State<Shared>, h: HeaderMap, UrlPath((map, what)): UrlPath<(String, String)>) -> Response {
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
        "restart" => spawn_job(&app, &s, &format!("restart {title}"), Some(&map.clone()), move |c| async move {
            server::stop(&c, &map).await?;
            server::backup(&c, &format!("restart-{map}")).await?;
            server::start(&c, &map).await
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

/// Start every map, stop every map, restart the running ones, update or back up.
async fn cluster_action(State(app): State<Shared>, h: HeaderMap, UrlPath(what): UrlPath<String>) -> Response {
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
        "restart-running" => spawn_job(&app, &s, "restart the running maps", None, |c| async move {
            let was = server::running(&c).await;
            for m in &was {
                server::stop(&c, m).await?;
            }
            server::backup(&c, "restart").await?;
            for m in &was {
                server::start(&c, m).await?;
            }
            Ok(())
        }),
        "update" => spawn_job(&app, &s, "update", None, |c| async move {
            let was = server::running(&c).await;
            for m in &was {
                server::stop(&c, m).await?;
            }
            server::backup(&c, "update").await?;
            server::update(&c).await?;
            for m in &was {
                server::start(&c, m).await?;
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
struct Text {
    text: String,
    /// The map to send it to; every running map when absent.
    map: Option<String>,
}

/// Runs a command on one map, or on every running map, and returns each reply.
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
        let r = server::rcon(c, &m, cmd).await;
        let title = c.map_info(&m).map(|i| i.title).unwrap_or(m);
        out.push(json!({ "map": title, "reply": r.unwrap_or_else(|e| format!("({e})")) }));
    }
    Ok(out)
}

async fn console(State(app): State<Shared>, h: HeaderMap, Json(t): Json<Text>) -> Response {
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

async fn broadcast(State(app): State<Shared>, h: HeaderMap, Json(t): Json<Text>) -> Response {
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

/// Kick or ban a player by Steam id (`/api/player/kick`, `/api/player/ban`, `/api/player/unban`).
async fn player(State(app): State<Shared>, h: HeaderMap, UrlPath(what): UrlPath<String>, Json(t): Json<Text>) -> Response {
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
    // A ban is for the whole cluster; a kick is for the map they're on.
    let map = if what == "kick" { t.map.as_deref() } else { None };
    match on_maps(&app.cfg(), map, &format!("{cmd} {}", t.text)).await {
        Ok(r) => Json(json!({ "replies": r })).into_response(),
        Err(r) => r,
    }
}

/// Everything editable, for the settings page.
async fn get_settings(State(app): State<Shared>, h: HeaderMap) -> Response {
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
        "official_maps": config::MAPS.iter().map(|(m, t)| json!({ "map": m, "title": t, "installed": installed.contains(m), "on": c.maps.iter().any(|x| x == m) })).collect::<Vec<_>>(),
        "custom_maps": c.custom_maps,
        "mods": c.mods,
        "admins": c.admins,
        "settings": c.settings,
        "extra_ini": if owner { serde_json::to_value(&c.extra_ini).unwrap() } else { Value::Null },
        "catalog": serde_json::from_str::<Vec<Value>>(config::CATALOG).unwrap().into_iter().filter(|s| s["topic"] != "Panel").collect::<Vec<_>>(),
    }))
    .into_response()
}

/// Saves whichever parts the request carries; checks the whole result before saving.
async fn put_settings(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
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
    if let Some(new) = v.get("settings").and_then(|s| s.as_object()) {
        // Settings the panel sets itself (name, passwords, ports, mods) have their own fields.
        let known: std::collections::HashSet<String> = config::catalog().iter().filter(|x| x.topic != "Panel").map(|x| config::setting_key(&x.file, &x.section, &x.name)).collect();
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
    let list = |key: &str| -> Option<Vec<String>> { v.get(key)?.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect()) };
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
    let changes = settings_changes(&app.cfg(), &c);
    if changes.is_empty() {
        return Json(json!({ "ok": true, "note": "Nothing changed." })).into_response();
    }
    if let Err(e) = app.save(c) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.audit(&s, &format!("changed {}", changes.join("; ")));
    Json(json!({ "ok": true, "note": "Saved. Each map uses it the next time it starts; Restart running maps to use it now." })).into_response()
}

/// What a settings save changed, for the activity log: values for settings, only the
/// fact for passwords.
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

/// Names and pictures of Steam Workshop items, from Steam's public API.
async fn workshop(State(app): State<Shared>, h: HeaderMap, Json(ids): Json<Vec<String>>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    match workshop_details(ids).await {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
struct Search {
    q: String,
}

/// ARK Workshop items matching a search, most relevant first: the ids come from the
/// Workshop's own search page (Steam's search API needs a key), the details from the
/// public API.
async fn workshop_search(State(app): State<Shared>, h: HeaderMap, axum::extract::Query(s): axum::extract::Query<Search>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let q: String = s.q.chars().filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-').take(80).collect();
    if q.trim().is_empty() {
        return Json(json!({ "items": [] })).into_response();
    }
    let url = format!("https://steamcommunity.com/workshop/browse/?appid=346110&browsesort=textsearch&section=readytouseitems&searchtext={}", q.trim().replace(' ', "+"));
    let page = match tokio::process::Command::new("curl").args(["-s", "-m", "15", &url]).output().await {
        Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
        Err(e) => return err(StatusCode::BAD_GATEWAY, e.to_string()),
    };
    let mut ids: Vec<String> = vec![];
    for part in page.split("filedetails/?id=").skip(1) {
        let id: String = part.chars().take_while(char::is_ascii_digit).collect();
        if config::valid_mod_id(&id) && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids.truncate(12);
    match workshop_details(ids).await {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

async fn workshop_details(ids: Vec<String>) -> Result<Vec<Value>, String> {
    let ids: Vec<String> = ids.into_iter().filter(|i| config::valid_mod_id(i)).take(100).collect();
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let mut args = vec!["-s".to_string(), "-m".into(), "15".into(), "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/".into(), "-d".into(), format!("itemcount={}", ids.len())];
    for (i, id) in ids.iter().enumerate() {
        args.push("-d".into());
        args.push(format!("publishedfileids[{i}]={id}"));
    }
    let out = tokio::process::Command::new("curl").args(&args).output().await.map_err(|e| e.to_string())?.stdout;
    let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    Ok(v["response"]["publishedfiledetails"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|d| {
                    json!({
                        "id": d["publishedfileid"],
                        "title": d["title"],
                        "preview": d["preview_url"],
                        "app": d["consumer_app_id"],
                        "size_mb": d["file_size"].as_u64().map(|b| b / 1048576),
                        "updated": d["time_updated"],
                        "subscribers": d["lifetime_subscriptions"],
                        "found": d["result"] == 1,
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

async fn backups(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    Json(json!({ "backups": server::list_backups(&app.cfg()) })).into_response()
}

async fn backup_action(State(app): State<Shared>, h: HeaderMap, UrlPath((name, what)): UrlPath<(String, String)>) -> Response {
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

async fn logs(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let mut server = vec![];
    for m in server::running(&c).await {
        let title = c.map_info(&m).map(|i| i.title).unwrap_or_else(|| m.clone());
        server.push(json!({ "map": title, "lines": server::tail(&c.server_log(&m), 60) }));
    }
    Json(json!({ "server": server, "activity": server::tail(&c.audit_log(), 100) })).into_response()
}

#[derive(Deserialize)]
struct Passwords {
    owner: Option<String>,
    friend: Option<String>,
}

async fn passwords(State(app): State<Shared>, h: HeaderMap, Json(p): Json<Passwords>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Err(r) = owner_only(&s) {
        return r;
    }
    let mut c = app.cfg();
    for (which, pw) in [("owner", &p.owner), ("friend", &p.friend)] {
        let Some(pw) = pw.as_deref().filter(|p| !p.is_empty()) else { continue };
        if pw.len() < 8 {
            return err(StatusCode::BAD_REQUEST, "passwords need at least 8 characters");
        }
        if which == "owner" { c.owner_password = hash(pw) } else { c.friend_password = hash(pw) }
        app.audit(&s, &format!("changed the {which} password"));
        // Everyone who signed in with the old password signs in again; the owner
        // changing it stays signed in here.
        let (role, mine) = (if which == "owner" { Role::Owner } else { Role::Friend }, session_token(&h));
        app.edit_sessions(|m| m.retain(|t, x| x.role != role || *t == mine));
    }
    match app.save(c) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn page() -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Html(include_str!("../static/index.html"))).into_response()
}

/// The panel's settings file: `ARK_CONFIG`, or `/srv/ark/panel.json`.
fn config_path() -> PathBuf {
    std::env::var_os("ARK_CONFIG").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/srv/ark/panel.json"))
}

/// The token the `ark` command uses, made the first time the panel starts.
fn load_token(ark_dir: &std::path::Path) -> String {
    let path = ark_dir.join(".token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        return t.trim().to_string();
    }
    let t = random_token(32);
    let _ = write_private(&path, &t);
    t
}

/// Writes a file only the ark user can read.
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path)?.write_all(text.as_bytes())
}

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let path = config_path();
    match a.first().map(String::as_str) {
        Some("init") if a.len() == 3 => {
            if path.exists() {
                eprintln!("{} already exists", path.display());
                std::process::exit(1);
            }
            let (owner, friend) = (random_password(), random_password());
            let c = Config {
                listen: "127.0.0.1:8080".into(),
                public_host: a[2].clone(),
                ark_dir: PathBuf::from(&a[1]),
                steamcmd: PathBuf::from(&a[1]).join("steamcmd/steamcmd.sh"),
                cluster_id: format!("ark-{}", random_token(8)),
                owner_password: hash(&owner),
                friend_password: hash(&friend),
                friends_can_use_console: true,
                game: config::Game::new(random_password().replace('-', "")[..8].to_string(), random_token(12)),
                maps: config::DEFAULT_MAPS.iter().map(|m| m.to_string()).collect(),
                custom_maps: vec![],
                mods: vec![],
                admins: vec![],
                settings: Default::default(),
                extra_ini: Default::default(),
            };
            c.save(&path).unwrap_or_else(|e| panic!("{e}"));
            println!("owner password: {owner}\nfriend password: {friend}\njoin password: {}", c.game.server_password);
        }
        Some("serve") => {
            let mut c = Config::load(&path).unwrap_or_else(|e| panic!("{e}"));
            if c.cluster_id.is_empty() {
                c.cluster_id = format!("ark-{}", random_token(8));
                c.save(&path).unwrap_or_else(|e| panic!("{e}"));
            }
            let _ = std::fs::create_dir_all(&c.ark_dir);
            let token = load_token(&c.ark_dir);
            let listen = c.listen.clone();
            let sessions = std::fs::read_to_string(c.ark_dir.join("sessions.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            let app = Arc::new(App { path, token, cfg: RwLock::new(c), sessions: Mutex::new(sessions), failures: Mutex::default() });
            let routes = Router::new()
                .route("/", get(page))
                .route("/api/login", post(login))
                .route("/api/logout", post(logout))
                .route("/api/status", get(status))
                .route("/api/map/{map}/{what}", post(map_action))
                .route("/api/cluster/{what}", post(cluster_action))
                .route("/api/console", post(console))
                .route("/api/broadcast", post(broadcast))
                .route("/api/player/{what}", post(player))
                .route("/api/workshop", post(workshop))
                .route("/api/workshop/search", get(workshop_search))
                .route("/api/settings", get(get_settings).put(put_settings))
                .route("/api/backups", get(backups))
                .route("/api/backups/{name}/{what}", post(backup_action))
                .route("/api/logs", get(logs))
                .route("/api/passwords", post(passwords))
                .with_state(app);
            let l = tokio::net::TcpListener::bind(&listen).await.unwrap_or_else(|e| panic!("{listen}: {e}"));
            println!("ark panel on http://{listen}");
            axum::serve(l, routes).await.unwrap();
        }
        _ => {
            // Everything else is the command line; it talks to the running panel.
            let args = a.clone();
            let r = tokio::task::spawn_blocking(move || cli::run(&args, &path)).await.unwrap();
            if let Err(e) = r {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
}

