//! ark-panel: a website for running an ARK: Survival Evolved dedicated server.
//!
//! ```text
//! ark-panel init <panel.json> <ark dir> <public host>   write a starting config with fresh passwords
//! ark-panel password <panel.json> owner|friend <new>    set a login password
//! ark-panel serve <panel.json>                          run the website
//! ```
//!
//! People sign in with their name and one of two passwords: the owner's, or the one
//! shared with friends. Everything anyone does is written to audit.log with their name.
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
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Owner,
    Friend,
}

#[derive(Clone)]
struct Session {
    name: String,
    role: Role,
    seen: Instant,
}

struct App {
    path: PathBuf,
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
        if changing && h.get("x-ark-panel").is_none() {
            return Err(err(StatusCode::FORBIDDEN, "missing X-Ark-Panel header"));
        }
        let token = session_token(h);
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, s| s.seen.elapsed() < Duration::from_secs(30 * 86400));
        match sessions.get_mut(&token) {
            Some(s) => {
                s.seen = Instant::now();
                Ok(s.clone())
            }
            None => Err(err(StatusCode::UNAUTHORIZED, "sign in first")),
        }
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
    let s = Session { name, role, seen: Instant::now() };
    app.audit(&s, "signed in");
    app.sessions.lock().unwrap().insert(token.clone(), s);
    let cookie = format!("ark_session={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={}", 30 * 86400);
    ([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response()
}

async fn logout(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Ok(s) = app.session(&h, true) {
        app.audit(&s, "signed out");
        app.sessions.lock().unwrap().remove(&session_token(&h));
    }
    ([(header::SET_COOKIE, "ark_session=; Path=/; Max-Age=0")], Json(json!({ "ok": true }))).into_response()
}

async fn status(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.session(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let c = app.cfg();
    let installed = c.server_dir().join("ShooterGame/Binaries/Linux/ShooterGameServer").exists();
    let active = server::is_active(&c.unit).await;
    let stats = match server::main_pid(&c.unit).await {
        Some(pid) if active => server::proc_stats(pid),
        _ => None,
    };
    let (state, players) = if !active {
        ("stopped", vec![])
    } else {
        match server::rcon(&c, "ListPlayers").await {
            Ok(r) => ("online", arkrcon::parse_players(&r)),
            Err(_) => ("starting", vec![]),
        }
    };
    let job = server::JOB.lock().unwrap().clone();
    Json(json!({
        "me": { "name": s.name, "owner": s.role == Role::Owner, "console": s.role == Role::Owner || c.friends_can_use_console },
        "installed": installed,
        "state": state,
        "stats": stats,
        "players": players.iter().map(|(n, id)| json!({ "name": n, "id": id })).collect::<Vec<_>>(),
        "join": {
            "address": format!("{}:{}", c.public_host, c.game.port),
            "steam": format!("steam://connect/{}:{}", c.public_host, c.game.query_port),
            "password": c.game.server_password,
            "name": c.game.session_name,
            "map": c.game.map,
        },
        "job": job,
    }))
    .into_response()
}

/// Starts a long job on its own task; the page follows it through /api/status.
fn spawn_job<F>(app: &Shared, s: &Session, name: &str, f: impl FnOnce(Config) -> F + Send + 'static) -> Response
where
    F: std::future::Future<Output = Result<(), String>> + Send + 'static,
{
    if let Err(e) = server::begin_job(name, &s.name) {
        return err(StatusCode::CONFLICT, e);
    }
    app.audit(s, name);
    let c = app.cfg();
    tokio::spawn(async move {
        let r = f(c).await;
        server::end_job(&r);
    });
    Json(json!({ "ok": true })).into_response()
}

async fn action(State(app): State<Shared>, h: HeaderMap, UrlPath(what): UrlPath<String>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    match what.as_str() {
        "start" => spawn_job(&app, &s, "start", |c| async move { server::start(&c).await }),
        "stop" => spawn_job(&app, &s, "stop", |c| async move {
            server::stop(&c).await?;
            server::backup(&c, "stop").await.map(|_| ())
        }),
        "restart" => spawn_job(&app, &s, "restart", |c| async move {
            server::stop(&c).await?;
            server::backup(&c, "restart").await?;
            server::start(&c).await
        }),
        "update" => spawn_job(&app, &s, "update", |c| async move {
            let was = server::is_active(&c.unit).await;
            server::stop(&c).await?;
            server::backup(&c, "update").await?;
            server::update(&c).await?;
            if was { server::start(&c).await } else { Ok(()) }
        }),
        "backup" => spawn_job(&app, &s, "backup", |c| async move {
            if server::is_active(&c.unit).await {
                let _ = server::rcon(&c, "SaveWorld").await;
            }
            server::backup(&c, "manual").await.map(|_| ())
        }),
        "save" => {
            app.audit(&s, "save world");
            match server::rcon(&app.cfg(), "SaveWorld").await {
                Ok(r) => Json(json!({ "reply": r })).into_response(),
                Err(e) => err(StatusCode::BAD_GATEWAY, e),
            }
        }
        _ => err(StatusCode::NOT_FOUND, "unknown action"),
    }
}

#[derive(Deserialize)]
struct Text {
    text: String,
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
    app.audit(&s, &format!("console: {cmd}"));
    match server::rcon(&c, &cmd).await {
        Ok(r) => Json(json!({ "reply": r })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

async fn broadcast(State(app): State<Shared>, h: HeaderMap, Json(t): Json<Text>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let msg = t.text.trim().replace(['\r', '\n'], " ");
    app.audit(&s, &format!("broadcast: {msg}"));
    match server::rcon(&app.cfg(), &format!("Broadcast {msg} ({})", s.name)).await {
        Ok(r) => Json(json!({ "reply": r })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

async fn kick(State(app): State<Shared>, h: HeaderMap, Json(t): Json<Text>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if !t.text.chars().all(|c| c.is_ascii_digit()) || t.text.is_empty() {
        return err(StatusCode::BAD_REQUEST, "not a player id");
    }
    app.audit(&s, &format!("kick {}", t.text));
    match server::rcon(&app.cfg(), &format!("KickPlayer {}", t.text)).await {
        Ok(r) => Json(json!({ "reply": r })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// Maps the installed server can load (a map is offered only if its file is there).
fn maps(c: &Config) -> Vec<&'static str> {
    const ALL: [&str; 12] = [
        "TheIsland", "TheCenter", "ScorchedEarth_P", "Ragnarok", "Aberration_P", "Extinction", "Valguero_P", "Genesis", "CrystalIsles", "Gen2", "LostIsland", "Fjordur",
    ];
    let content = c.server_dir().join("ShooterGame/Content");
    let mut found = std::collections::HashSet::new();
    let mut stack = vec![content];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                if p.extension().is_some_and(|x| x == "umap") {
                    found.insert(stem.to_string());
                }
            }
        }
    }
    ALL.into_iter().filter(|m| found.contains(*m) || *m == c.game.map).collect()
}

async fn get_settings(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.session(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let c = app.cfg();
    let mut g = serde_json::to_value(&c.game).unwrap();
    if s.role != Role::Owner {
        g["admin_password"] = Value::Null;
        g["extra_args"] = Value::Null;
    }
    let c2 = c.clone();
    let maps = tokio::task::spawn_blocking(move || maps(&c2)).await.unwrap_or_default();
    Json(json!({ "game": g, "maps": maps, "friends_can_use_console": c.friends_can_use_console })).into_response()
}

async fn put_settings(State(app): State<Shared>, h: HeaderMap, Json(v): Json<Value>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let mut c = app.cfg();
    let mut g = serde_json::to_value(&c.game).unwrap();
    let owner = s.role == Role::Owner;
    let Some(new) = v.get("game").and_then(|g| g.as_object()) else { return err(StatusCode::BAD_REQUEST, "no settings") };
    for (k, val) in new {
        if !owner && (k == "admin_password" || k == "extra_args" || k.ends_with("port")) {
            continue;
        }
        if g.get(k).is_some() && !val.is_null() {
            g[k] = val.clone();
        }
    }
    let game: config::Game = match serde_json::from_value(g) {
        Ok(g) => g,
        Err(e) => return err(StatusCode::BAD_REQUEST, e.to_string()),
    };
    if let Err(e) = config::check_game(&game) {
        return err(StatusCode::BAD_REQUEST, e);
    }
    c.game = game;
    if owner {
        if let Some(b) = v.get("friends_can_use_console").and_then(|b| b.as_bool()) {
            c.friends_can_use_console = b;
        }
    }
    if let Err(e) = server::write_start_script(&c).and_then(|_| app.save(c)) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.audit(&s, "changed settings");
    Json(json!({ "ok": true, "note": "Saved. Restart the server to use the new settings." })).into_response()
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
        "restore" => spawn_job(&app, &s, &format!("restore {name}"), move |c| async move { server::restore(&c, &name).await }),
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
    Json(json!({ "server": server::tail(&c.server_log(), 150), "activity": server::tail(&c.audit_log(), 100) })).into_response()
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
    }
    match app.save(c) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn page() -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Html(include_str!("../static/index.html"))).into_response()
}

fn usage() -> ! {
    eprintln!("usage:\n  ark-panel init <panel.json> <ark dir> <public host>\n  ark-panel password <panel.json> owner|friend <new>\n  ark-panel serve <panel.json>");
    std::process::exit(2)
}

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    match a.get(1).map(String::as_str) {
        Some("init") if a.len() == 5 => {
            let path = PathBuf::from(&a[2]);
            if path.exists() {
                eprintln!("{} already exists", path.display());
                std::process::exit(1);
            }
            let (owner, friend) = (random_password(), random_password());
            let c = Config {
                listen: "127.0.0.1:8080".into(),
                public_host: a[4].clone(),
                ark_dir: PathBuf::from(&a[3]),
                steamcmd: dirs_home().join("steamcmd/steamcmd.sh"),
                unit: "ark-server.service".into(),
                owner_password: hash(&owner),
                friend_password: hash(&friend),
                friends_can_use_console: true,
                game: config::Game {
                    map: "TheIsland".into(),
                    session_name: "ARK".into(),
                    server_password: random_password().replace('-', "")[..8].to_string(),
                    admin_password: random_token(12),
                    max_players: 10,
                    port: 7777,
                    query_port: 27015,
                    rcon_port: 27020,
                    pve: false,
                    difficulty_offset: 1.0,
                    xp_multiplier: 1.0,
                    taming_speed_multiplier: 1.0,
                    harvest_amount_multiplier: 1.0,
                    day_cycle_speed_scale: 1.0,
                    low_tick_when_empty: false,
                    extra_args: String::new(),
                },
            };
            c.save(&path).unwrap_or_else(|e| panic!("{e}"));
            println!("owner password: {owner}\nfriend password: {friend}\njoin password: {}", c.game.server_password);
        }
        Some("password") if a.len() == 5 => {
            let path = PathBuf::from(&a[2]);
            let mut c = Config::load(&path).unwrap_or_else(|e| panic!("{e}"));
            match a[3].as_str() {
                "owner" => c.owner_password = hash(&a[4]),
                "friend" => c.friend_password = hash(&a[4]),
                _ => usage(),
            }
            c.save(&path).unwrap_or_else(|e| panic!("{e}"));
            println!("{} password changed", a[3]);
        }
        Some("serve") if a.len() == 3 => {
            let path = PathBuf::from(&a[2]);
            let c = Config::load(&path).unwrap_or_else(|e| panic!("{e}"));
            let _ = std::fs::create_dir_all(&c.ark_dir);
            if c.server_dir().join("ShooterGame").exists() {
                let _ = server::write_start_script(&c);
            }
            let listen = c.listen.clone();
            let app = Arc::new(App { path, cfg: RwLock::new(c), sessions: Mutex::default(), failures: Mutex::default() });
            let routes = Router::new()
                .route("/", get(page))
                .route("/api/login", post(login))
                .route("/api/logout", post(logout))
                .route("/api/status", get(status))
                .route("/api/server/{what}", post(action))
                .route("/api/console", post(console))
                .route("/api/broadcast", post(broadcast))
                .route("/api/kick", post(kick))
                .route("/api/settings", get(get_settings).put(put_settings))
                .route("/api/backups", get(backups))
                .route("/api/backups/{name}/{what}", post(backup_action))
                .route("/api/logs", get(logs))
                .route("/api/passwords", post(passwords))
                .with_state(app);
            let l = tokio::net::TcpListener::bind(&listen).await.unwrap_or_else(|e| panic!("{listen}: {e}"));
            println!("ark-panel on http://{listen}");
            axum::serve(l, routes).await.unwrap();
        }
        _ => usage(),
    }
}

fn dirs_home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}
