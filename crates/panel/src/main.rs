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
mod analytics;
mod arksplit;
mod bob;
mod bob_kb;
mod cli;
mod config;
mod dinos;
mod gate;
mod handover;
mod http;
mod modinstall;
mod mods;
mod pack;
mod pelican;
mod server;
mod testmap;
mod util;
mod wait;

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use config::{Config, Template};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
enum Role {
    Owner,
    Friend,
}

fn role_for_email(c: &Config, email: &str) -> Option<Role> {
    if c.owner_emails.iter().any(|e| e.eq_ignore_ascii_case(email)) {
        Some(Role::Owner)
    } else if c.friend_emails.iter().any(|e| e.eq_ignore_ascii_case(email)) {
        Some(Role::Friend)
    } else {
        None
    }
}

/// A signed-in browser. Kept in sessions.json so a website restart (every deploy)
/// signs nobody out.
#[derive(Clone, Serialize, Deserialize)]
struct Session {
    name: String,
    #[serde(default)]
    email: Option<String>,
    #[serde(default)]
    picture: Option<String>,
    role: Role,
    /// Unix seconds; a session lasts 30 days from sign-in, like its cookie.
    since: u64,
}

#[derive(Clone, Deserialize)]
struct GoogleOAuth {
    client_id: String,
    client_secret: String,
    redirect_uri: String,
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
    google: Option<GoogleOAuth>,
    pelican: Option<pelican::PelicanConfig>,
    cfg: RwLock<Config>,
    sessions: Mutex<HashMap<String, Session>>,
    /// Short-lived OAuth PKCE challenges keyed by CSRF `state`.
    oauth_states: Mutex<HashMap<String, (String, Instant)>>,
    /// Failed sign-ins per address: (count, first failure). Ten wrong passwords lock
    /// that address out for ten minutes, so the password can't be guessed by brute force.
    failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    /// Broadcast channel for real-time Server-Sent Events (`/api/events`).
    events: tokio::sync::broadcast::Sender<&'static str>,
    /// Latest live map telemetry snapshot maintained by the background poller so `/api/status`
    /// answers in <1 ms and multiple open tabs never multiply RCON traffic.
    live_maps: RwLock<Vec<Value>>,
    poll_nudge: tokio::sync::Notify,
    /// Signaled on SIGTERM/Ctrl+C (after in-flight jobs finish) so open `/api/events` SSE streams
    /// close immediately and `axum::serve`'s graceful shutdown completes in milliseconds instead
    /// of hanging until systemd's `TimeoutStopSec`.
    shutdown: tokio::sync::watch::Sender<bool>,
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
        self.poll_nudge.notify_one();
        let _ = self.events.send("settings");
        Ok(())
    }

    fn notify(&self, kind: &'static str) {
        self.poll_nudge.notify_one();
        let _ = self.events.send(kind);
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
            return Ok(Session { name: "ark command".into(), email: None, picture: None, role: Role::Owner, since: now_secs() });
        }
        if changing && h.get("x-ark-panel").is_none() {
            return Err(err(StatusCode::FORBIDDEN, "missing X-Ark-Panel header"));
        }
        let token = session_token(h);
        let mut s = match self.sessions.lock().unwrap().get(&token) {
            Some(s) if now_secs() < s.since + SESSION_SECS => s.clone(),
            _ => return Err(err(StatusCode::UNAUTHORIZED, "sign in first")),
        };
        // Re-check Google accounts against the live access list so removals and demotions apply immediately.
        if let Some(ref email) = s.email {
            let Some(live_role) = role_for_email(&self.cfg(), email) else {
                return Err(err(StatusCode::UNAUTHORIZED, "account access has been revoked"));
            };
            s.role = live_role;
        }
        Ok(s)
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

fn cookie_val(h: &HeaderMap, key: &str) -> String {
    let prefix = format!("{key}=");
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| kv.trim().strip_prefix(&prefix))
        .unwrap_or("")
        .to_string()
}

fn session_token(h: &HeaderMap) -> String {
    cookie_val(h, "ark_session")
}

fn password_login_allowed(app: &App, c: &Config) -> bool {
    match c.allow_password_login {
        Some(v) => v,
        None => app.google.is_none(),
    }
}

async fn auth_info(State(app): State<Shared>) -> Response {
    let c = app.cfg();
    Json(json!({
        "google": app.google.is_some(),
        "password": password_login_allowed(&app, &c),
        "cluster": c.game.session_name,
    }))
    .into_response()
}

async fn google_start(State(app): State<Shared>) -> Response {
    let Some(g) = app.google.as_ref() else {
        return err(StatusCode::NOT_FOUND, "Google sign-in is not configured");
    };
    let state = random_token(24);
    let verifier = random_token(32);
    let challenge = util::base64url(&util::sha256(verifier.as_bytes()));
    {
        let mut m = app.oauth_states.lock().unwrap();
        m.retain(|_, (_, t)| t.elapsed() < Duration::from_secs(600));
        m.insert(state.clone(), (verifier, Instant::now()));
    }
    let url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&state={}&code_challenge={}&code_challenge_method=S256&prompt=select_account",
        util::url_encode(&g.client_id),
        util::url_encode(&g.redirect_uri),
        util::url_encode("openid email profile"),
        util::url_encode(&state),
        util::url_encode(&challenge),
    );
    let cookie = format!("ark_oauth_state={state}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=600");
    ([(header::SET_COOKIE, cookie)], Redirect::temporary(&url)).into_response()
}

#[derive(Deserialize)]
struct OAuthCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

fn auth_error_page(title: &str, msg: &str) -> Response {
    let html = format!(
        "<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>{title}</title>\
         <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#0b0e12;color:#e6edf3;font:14px/1.5 system-ui,sans-serif;padding:20px}}\
         main{{max-width:440px;background:#12171e;border:1px solid #232d39;border-radius:10px;padding:24px}}\
         h1{{font:600 1.25rem system-ui,sans-serif;margin:0 0 8px}}p{{color:#8b98a8;margin:0 0 18px}}a{{display:inline-block;padding:8px 14px;border-radius:6px;background:#22d3ee;color:#0b0e12;font-weight:600;text-decoration:none}}</style></head>\
         <body><main><h1>{title}</h1><p>{msg}</p><a href='/'>Back to sign in</a></main></body></html>"
    );
    (StatusCode::FORBIDDEN, Html(html)).into_response()
}

async fn google_callback(State(app): State<Shared>, h: HeaderMap, Query(q): Query<OAuthCallback>) -> Response {
    let Some(g) = app.google.clone() else {
        return auth_error_page("Google sign-in unavailable", "Google sign-in is not configured on this server.");
    };
    if let Some(e) = q.error {
        return auth_error_page("Sign-in cancelled", &format!("Google returned: {e}"));
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return auth_error_page("Invalid callback", "Missing authorization code or state.");
    };
    let cookie_state = cookie_val(&h, "ark_oauth_state");
    if cookie_state.is_empty() || cookie_state != state {
        return auth_error_page("Session expired", "Sign-in state did not match. Please try signing in again.");
    }
    let verifier = {
        let mut m = app.oauth_states.lock().unwrap();
        m.retain(|_, (_, t)| t.elapsed() < Duration::from_secs(600));
        m.remove(&state).map(|(v, _)| v)
    };
    let Some(verifier) = verifier else {
        return auth_error_page("Session expired", "That sign-in attempt timed out. Please try again.");
    };

    let token_cfg = format!(
        "request = \"POST\"\nurl = \"https://oauth2.googleapis.com/token\"\n\
         data-urlencode = \"code={}\"\n\
         data-urlencode = \"client_id={}\"\n\
         data-urlencode = \"client_secret={}\"\n\
         data-urlencode = \"redirect_uri={}\"\n\
         data-urlencode = \"code_verifier={}\"\n\
         data-urlencode = \"grant_type=authorization_code\"\n",
        http::curl_escape(&code),
        http::curl_escape(&g.client_id),
        http::curl_escape(&g.client_secret),
        http::curl_escape(&g.redirect_uri),
        http::curl_escape(&verifier),
    );
    let Ok(out) = http::curl_stdin(&token_cfg, 15).await else {
        return auth_error_page("Sign-in failed", "Could not reach Google to finish signing in.");
    };
    let tv: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    let Some(access_token) = tv["access_token"].as_str() else {
        return auth_error_page("Sign-in failed", "Google did not return an access token. Please try again.");
    };

    let user_cfg = format!(
        "url = \"https://openidconnect.googleapis.com/v1/userinfo\"\nheader = \"Authorization: Bearer {}\"\n",
        http::curl_escape(access_token),
    );
    let Ok(uout) = http::curl_stdin(&user_cfg, 15).await else {
        return auth_error_page("Sign-in failed", "Could not load your Google profile.");
    };
    let uv: Value = serde_json::from_slice(&uout).unwrap_or(Value::Null);
    let email = uv["email"].as_str().unwrap_or("").trim().to_ascii_lowercase();
    let verified = uv["email_verified"].as_bool().unwrap_or(false);
    if email.is_empty() || !verified {
        return auth_error_page("Email not verified", "Your Google account must have a verified email address.");
    }
    let display_name = uv["name"].as_str().filter(|s| !s.trim().is_empty()).unwrap_or(&email).chars().take(48).collect::<String>();
    let picture = uv["picture"].as_str().map(String::from);

    let c = app.cfg();
    let Some(role) = role_for_email(&c, &email) else {
        return auth_error_page(
            "Not on the access list",
            &format!("Signed in as <b>{email}</b>, which isn't approved for this server yet. Ask the server owner to add your Gmail under Access &amp; Whitelist."),
        );
    };

    let token = random_token(32);
    let s = Session { name: display_name, email: Some(email.clone()), picture, role, since: now_secs() };
    app.audit(&s, &format!("signed in with Google ({email})"));
    app.edit_sessions(|m| {
        m.insert(token.clone(), s);
    });
    let session_cookie = format!("ark_session={token}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={SESSION_SECS}");
    let clear_state = "ark_oauth_state=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0".to_string();
    let mut headers = HeaderMap::new();
    headers.append(header::SET_COOKIE, session_cookie.parse().unwrap());
    headers.append(header::SET_COOKIE, clear_state.parse().unwrap());
    (headers, Redirect::temporary("/")).into_response()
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
    let c = app.cfg();
    if !password_login_allowed(&app, &c) {
        return err(StatusCode::FORBIDDEN, "password login is turned off; sign in with Google");
    }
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
    let role = if verify(&l.password, &c.owner_password) {
        Role::Owner
    } else if verify(&l.password, &c.friend_password) {
        Role::Friend
    } else {
        app.failures.lock().unwrap().entry(ip).or_insert((0, Instant::now())).0 += 1;
        return err(StatusCode::UNAUTHORIZED, "wrong password");
    };
    let token = random_token(32);
    let s = Session { name, email: None, picture: None, role, since: now_secs() };
    app.audit(&s, "signed in");
    app.edit_sessions(|m| {
        m.insert(token.clone(), s);
    });
    let cookie = format!("ark_session={token}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={}", 30 * 86400);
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

async fn collect_maps_status(c: &Config) -> Vec<Value> {
    let cluster = c.cluster_maps();
    let mut set = tokio::task::JoinSet::new();
    for (pos, m) in cluster.into_iter().enumerate() {
        let c2 = c.clone();
        set.spawn(async move {
            let unit = c2.unit(&m.map);
            let active = server::is_active(&unit).await;
            let (stats, state, players) = if !active {
                (None, "stopped", vec![])
            } else {
                let (st, rcon) = tokio::join!(
                    server::unit_stats(&unit),
                    server::rcon_with_timeout(&c2, &m.map, "ListPlayers", Duration::from_secs(3)),
                );
                match rcon {
                    Ok(r) => (st, "online", arkrcon::parse_players(&r)),
                    Err(_) => (st, "starting", vec![]),
                }
            };
            let (port, query, _) = config::ports(&c2.game, m.index);
            // Steam's `steam://connect/` handler often fails on DNS hostnames; resolve IPv4 when available.
            let steam_host = std::net::ToSocketAddrs::to_socket_addrs(&(c2.public_host.as_str(), query))
                .ok()
                .and_then(|mut it| it.find_map(|a| match a { std::net::SocketAddr::V4(v4) => Some(v4.ip().to_string()), _ => None }))
                .unwrap_or_else(|| c2.public_host.clone());
            (
                pos,
                json!({
                    "map": m.map,
                    "title": m.title,
                    "custom": m.mod_id.is_some(),
                    "state": state,
                    "stats": stats,
                    "players": players.iter().map(|(n, id)| json!({ "name": n, "id": id })).collect::<Vec<_>>(),
                    "address": format!("{}:{query}", c2.public_host),
                    "query_address": format!("{}:{query}", c2.public_host),
                    "game_address": format!("{}:{port}", c2.public_host),
                    "steam": format!("steam://connect/{steam_host}:{query}"),
                }),
            )
        });
    }
    let mut indexed = Vec::new();
    while let Some(Ok(item)) = set.join_next().await {
        indexed.push(item);
    }
    indexed.sort_by_key(|(pos, _)| *pos);
    indexed.into_iter().map(|(_, v)| v).collect()
}

fn spawn_status_poller(app: Shared) {
    tokio::spawn(async move {
        loop {
            let c = app.cfg();
            let maps = collect_maps_status(&c).await;
            *app.live_maps.write().unwrap() = maps;
            let _ = app.events.send("status");
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(4)) => {}
                _ = app.poll_nudge.notified() => {}
            }
        }
    });
}

async fn status(State(app): State<Shared>, h: HeaderMap) -> Response {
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

/// Real-time Server-Sent Events stream (`/api/events`): pushes instant updates on every
/// state/job/settings change plus a 6-second telemetry tick and 15-second keep-alive pings.
async fn events_stream(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let mut rx = app.events.subscribe();
    let mut shutdown_rx = app.shutdown.subscribe();
    let (tx, mpsc_rx) = tokio::sync::mpsc::channel::<Event>(16);
    tokio::spawn(async move {
        if *shutdown_rx.borrow() {
            return;
        }
        let mut tick = tokio::time::interval(Duration::from_secs(6));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await; // skip immediate tick
        loop {
            let kind = tokio::select! {
                _ = tx.closed() => break,
                _ = shutdown_rx.changed() => break,
                r = rx.recv() => match r {
                    Ok(k) => k,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => "status",
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                _ = tick.tick() => "tick",
            };
            if tx.send(Event::default().event(kind).data("1")).await.is_err() {
                break;
            }
        }
    });
    let mut res = Sse::new(MpscSseStream(mpsc_rx))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
        .into_response();
    res.headers_mut().insert("x-accel-buffering", header::HeaderValue::from_static("no"));
    res
}

struct MpscSseStream(tokio::sync::mpsc::Receiver<Event>);

impl futures_core::Stream for MpscSseStream {
    type Item = Result<Event, std::convert::Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.0.poll_recv(cx).map(|opt| opt.map(Ok))
    }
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
    app.notify("status");
    let app2 = app.clone();
    let c = app.cfg();
    tokio::spawn(server::JOB_ID.scope(id, async move {
        let r = f(c).await;
        server::end_job(id, &r);
        app2.notify("status");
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
    if let Some(new_maps) = v.get("map_settings").and_then(|s| s.as_object()) {
        let known: std::collections::HashSet<String> = config::catalog().iter().filter(|x| x.topic != "Panel").map(|x| config::setting_key(&x.file, &x.section, &x.name)).collect();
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
            let wanted = c.mods.clone();
            match mods::plan_ids(&active, &wanted) {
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
            let am = a.unwrap_or(&empty);
            let bm = b.unwrap_or(&empty);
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
    // Staging gate enforcement BEFORE saving panel.json or touching live maps when adding mods live.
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
        // Canary check: if any target map has players online, ensure an empty map goes first.
        let mut with_counts: Vec<(String, usize)> = Vec::new();
        for m in &live_mod_maps {
            let cnt = server::rcon_with_timeout(&c, m, "ListPlayers", Duration::from_secs(3))
                .await
                .map(|r| arkrcon::parse_players(&r).len())
                .unwrap_or(0);
            with_counts.push((m.clone(), cnt));
        }
        if let Err(e) = gate::plan_canary_order(&with_counts, None) {
            gate::record_live_change(&c, &s.name, &live_mod_maps[0], "gate_refused", "live mount canary check", "", "refused", &e);
            return err(StatusCode::CONFLICT, e);
        }
    }
    if let Err(e) = app.save(c.clone()) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.audit(&s, &format!("changed {}", changes.join("; ")));
    let live = server::apply_live_settings(&c, &s.name, restart_reasons, difficulty_changed).await;
    if !live_mod_maps.is_empty() {
        let mut with_counts: Vec<(String, usize)> = Vec::new();
        for m in &live_mod_maps {
            let cnt = server::rcon_with_timeout(&c, m, "ListPlayers", Duration::from_secs(3))
                .await
                .map(|r| arkrcon::parse_players(&r).len())
                .unwrap_or(0);
            with_counts.push((m.clone(), cnt));
        }
        let (empty_maps, pop_maps) = gate::plan_canary_order(&with_counts, None).unwrap_or((live_mod_maps.clone(), vec![]));
        let ordered_maps: Vec<(String, bool)> = empty_maps
            .into_iter()
            .map(|m| (m, false))
            .chain(pop_maps.into_iter().map(|m| (m, true)))
            .collect();
        let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
        let first_mod_id = live_mod_ids.first().map(u64::to_string);
        let first_hash = first_mod_id
            .as_deref()
            .and_then(|id| gate::hash_mod(&mods_dir, id).ok())
            .unwrap_or_default();
        // The other mods mounted with it: a crash blocks and strips them too.
        let other_mods: Vec<gate::ChangePart> = live_mod_ids
            .iter()
            .skip(1)
            .map(|id| gate::ChangePart { kind: "mod".into(), hash: gate::hash_mod(&mods_dir, &id.to_string()).unwrap_or_default(), mod_id: Some(id.to_string()) })
            .filter(|p| !p.hash.is_empty())
            .collect();
        for (m, has_players) in &ordered_maps {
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

async fn mods_status(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    Json(mods::status(&app.cfg()).await).into_response()
}

#[derive(Deserialize, Default)]
struct DinosQuery {
    #[serde(default)]
    refresh: Option<u8>,
}

async fn map_dinos(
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
    Json(json!({
        "server": server,
        "activity": server::tail(&c.audit_log(), 100),
        "live_changes": gate::read_live_changes(&c.gate_dir(), 100),
    }))
    .into_response()
}

async fn gate_status(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    Json(gate::gate_status_json(&app.cfg())).into_response()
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

#[derive(Deserialize)]
struct AccessUpdate {
    owner_emails: Option<Vec<String>>,
    friend_emails: Option<Vec<String>>,
    allow_password_login: Option<bool>,
}

fn clean_emails(list: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in list {
        let e = raw.trim().to_ascii_lowercase();
        if e.contains('@') && e.contains('.') && e.len() <= 120 && !out.contains(&e) {
            out.push(e);
        }
    }
    out
}

async fn update_access(State(app): State<Shared>, h: HeaderMap, Json(a): Json<AccessUpdate>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Err(r) = owner_only(&s) {
        return r;
    }
    let mut c = app.cfg();
    if let Some(owners) = a.owner_emails {
        let mut cleaned = clean_emails(owners);
        if let Some(my_email) = &s.email {
            if !cleaned.iter().any(|e| e.eq_ignore_ascii_case(my_email)) {
                cleaned.insert(0, my_email.clone());
            }
        }
        c.owner_emails = cleaned;
    }
    if let Some(friends) = a.friend_emails {
        c.friend_emails = clean_emails(friends);
    }
    if let Some(allow_pw) = a.allow_password_login {
        c.allow_password_login = Some(allow_pw);
    }
    let owners_n = c.owner_emails.len();
    let friends_n = c.friend_emails.len();
    if let Err(e) = app.save(c) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.audit(&s, &format!("updated access list ({owners_n} owners, {friends_n} friends)"));
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct SaveTemplate {
    name: String,
    #[serde(default)]
    note: String,
    settings: std::collections::BTreeMap<String, String>,
}

async fn save_template(State(app): State<Shared>, h: HeaderMap, Json(t): Json<SaveTemplate>) -> Response {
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
    let id = format!("tpl-{}", random_token(6));
    let mut c = app.cfg();
    c.templates.retain(|x| !x.name.eq_ignore_ascii_case(&name));
    c.templates.push(Template { id: id.clone(), name: name.clone(), note, settings: cleaned });
    if let Err(e) = app.save(c) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.audit(&s, &format!("saved custom template \"{name}\""));
    Json(json!({ "ok": true, "id": id })).into_response()
}

async fn delete_template(State(app): State<Shared>, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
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
async fn internal_dynamic_config(State(app): State<Shared>, h: HeaderMap) -> Response {
    if h.get("x-forwarded-for").is_some() {
        return (StatusCode::FORBIDDEN, "loopback only").into_response();
    }
    let body = config::dynamic_config_ini(&app.cfg());
    ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response()
}

async fn serve_icon(State(app): State<Shared>, UrlPath(file): UrlPath<String>) -> Response {
    serve_asset_file(&app.cfg().icons_dir(), &file)
}

async fn serve_map_art(State(app): State<Shared>, UrlPath(file): UrlPath<String>) -> Response {
    serve_asset_file(&app.cfg().maps_art_dir(), &file)
}

fn serve_asset_file(dir: &std::path::Path, file: &str) -> Response {
    let (ext, mime) = if file.ends_with(".png") {
        (4, "image/png")
    } else if file.ends_with(".jpg") {
        (4, "image/jpeg")
    } else if file.ends_with(".webp") {
        (5, "image/webp")
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if file.len() > 64 || !file[..file.len() - ext].chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = dir.join(file);
    match std::fs::read(&path) {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=604800")],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

fn load_client_players(c: &Config) -> Vec<Value> {
    let mut by_key: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    // 1. Persisted client loader status reports (`POST /api/client/status`).
    if let Ok(rd) = std::fs::read_dir(c.client_status_dir()) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&p) else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&raw) else { continue };
            let machine = v["machine"].as_str().unwrap_or("").trim().to_string();
            let player = v["player"].as_str().unwrap_or("").trim().to_string();
            let key = if !player.is_empty() {
                player.to_ascii_lowercase()
            } else if !machine.is_empty() {
                machine.to_ascii_lowercase()
            } else {
                continue;
            };
            by_key.insert(key, v);
        }
    }
    // 2. Live connected players' reported payload versions from `live-mods.json`.
    for m in c.cluster_maps() {
        let Ok(raw) = std::fs::read_to_string(c.map_dir(&m.map).join("live-mods.json")) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else { continue };
        for pl in v["players"].as_array().into_iter().flatten() {
            let name = pl["name"].as_str().unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            let pv = pl["payload_version"].as_u64();
            let key = name.to_ascii_lowercase();
            let entry = by_key.entry(key).or_insert_with(|| {
                json!({
                    "player": name,
                    "machine": "",
                    "loader_version": 1,
                    "payload_version": pv.unwrap_or(0),
                    "event": "online",
                    "detail": "",
                    "updated_at": stamp(),
                })
            });
            if let Some(obj) = entry.as_object_mut() {
                obj.insert("player".into(), Value::String(name.to_string()));
                obj.insert("online_map".into(), Value::String(m.title.clone()));
                if let Some(ver) = pv {
                    obj.insert("payload_version".into(), Value::Number(ver.into()));
                }
            }
        }
    }
    let mut out: Vec<Value> = by_key.into_values().collect();
    out.sort_by(|a, b| {
        let oa = a.get("online_map").is_some();
        let ob = b.get("online_map").is_some();
        ob.cmp(&oa).then_with(|| {
            b["updated_at"]
                .as_str()
                .unwrap_or("")
                .cmp(a["updated_at"].as_str().unwrap_or(""))
        })
    });
    out
}

fn store_client_status(dir: &std::path::Path, body: &[u8]) -> Result<String, (StatusCode, &'static str)> {
    if body.len() > 16 * 1024 {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "status exceeds 16 KB limit"));
    }
    let mut v: Value = serde_json::from_slice(body).map_err(|_| (StatusCode::BAD_REQUEST, "invalid JSON status"))?;
    let Some(obj) = v.as_object_mut() else {
        return Err((StatusCode::BAD_REQUEST, "status must be a JSON object"));
    };
    let machine = obj
        .get("machine")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let slug: String = machine
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(*c, '-' | '_'))
        .take(32)
        .collect();
    if slug.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "invalid machine name"));
    }
    // Preserve last known player name if this update (e.g. early boot) omitted it.
    let dst = dir.join(format!("{slug}.json"));
    if obj.get("player").and_then(|s| s.as_str()).unwrap_or("").trim().is_empty() {
        if let Ok(prev) = std::fs::read_to_string(&dst).and_then(|s| serde_json::from_str::<Value>(&s).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))) {
            if let Some(p) = prev.get("player").and_then(|s| s.as_str()).filter(|s| !s.is_empty()) {
                obj.insert("player".into(), Value::String(p.to_string()));
            }
        }
    }
    obj.insert("updated_at".into(), Value::String(stamp()));
    let ev = obj.get("event").and_then(|s| s.as_str()).unwrap_or("").to_string();
    std::fs::create_dir_all(dir).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "could not create status dir"))?;
    let tmp = dir.join(format!("{slug}.json.tmp"));
    let bytes = serde_json::to_vec(&v).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "serialize failed"))?;
    std::fs::write(&tmp, &bytes).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "write failed"))?;
    let _ = std::fs::rename(&tmp, &dst);

    // Log rollbacks & signature refusals to an append-only audit log for visibility.
    if matches!(ev.as_str(), "rollback" | "refused" | "hotswap") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("events.jsonl")) {
            let _ = f.write_all(&bytes);
            let _ = f.write_all(b"\n");
        }
    }
    Ok(slug)
}

async fn client_payload_latest(State(app): State<Shared>) -> Response {
    let path = app.cfg().client_payload_latest();
    match std::fs::read(&path) {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "no signed client payload published yet"),
    }
}

async fn client_payload_manifest(State(app): State<Shared>, UrlPath(ver): UrlPath<String>) -> Response {
    if ver.is_empty() || ver.len() > 12 || !ver.bytes().all(|b| b.is_ascii_digit()) {
        return err(StatusCode::BAD_REQUEST, "invalid payload version");
    }
    let path = app.cfg().client_payloads_dir().join(format!("v{ver}.json"));
    match std::fs::read(&path) {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "payload manifest not found"),
    }
}

async fn client_payload_dll(State(app): State<Shared>, UrlPath(ver): UrlPath<String>) -> Response {
    if ver.is_empty() || ver.len() > 12 || !ver.bytes().all(|b| b.is_ascii_digit()) {
        return err(StatusCode::BAD_REQUEST, "invalid payload version");
    }
    let path = app.cfg().client_payloads_dir().join(format!("v{ver}.dll"));
    match std::fs::read(&path) {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "payload DLL not found"),
    }
}

async fn upload_client_status(State(app): State<Shared>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    let c = app.cfg();
    let got = h.get("x-ark-report-token").and_then(|v| v.to_str().ok()).map(str::trim).unwrap_or("");
    if got != pack::telemetry_token(&c) {
        return err(StatusCode::UNAUTHORIZED, "invalid report token");
    }
    match store_client_status(&c.client_status_dir(), &body) {
        Ok(machine) => Json(json!({ "ok": true, "machine": machine })).into_response(),
        Err((code, msg)) => err(code, msg),
    }
}

async fn client_info(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let path = c.client_dll();
    let loader_version = std::fs::read_to_string(c.client_loader_meta())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["version"].as_u64())
        .unwrap_or(1);
    let payload = std::fs::read_to_string(c.client_payload_latest())
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .map(|v| {
            json!({
                "version": v["version"].as_u64().unwrap_or(0),
                "sha256": v["sha256"].as_str().unwrap_or(""),
                "size_mb": (v["size"].as_u64().unwrap_or(0) as f64) / 1048576.0,
                "built_at": v["built_at"].as_u64().unwrap_or(0),
                "note": v["note"].as_str().unwrap_or(""),
            })
        });
    let players = load_client_players(&c);
    match std::fs::read(&path) {
        Ok(bytes) => Json(json!({
            "available": true,
            "loader_version": loader_version,
            "size_mb": (bytes.len() as f64) / 1048576.0,
            "sha256": util::hex(&util::sha256(&bytes)),
            "payload": payload,
            "players": players,
        }))
        .into_response(),
        Err(_) => Json(json!({ "available": false, "payload": payload, "players": players })).into_response(),
    }
}

async fn client_dll(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let path = app.cfg().client_dll();
    match std::fs::read(&path) {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (header::CONTENT_DISPOSITION, "attachment; filename=\"d3d11.dll\""),
                (header::CACHE_CONTROL, "no-store"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "client patch DLL is not uploaded yet"),
    }
}

async fn client_pack_zip(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let Ok(dll_bytes) = std::fs::read(c.client_dll()) else {
        return err(StatusCode::NOT_FOUND, "client patch DLL is not uploaded yet");
    };
    let host_hdr = h
        .get("x-forwarded-host")
        .or_else(|| h.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with("127.") && !s.starts_with("localhost"))
        .unwrap_or("gameservers.noisemakerjon.com");
    let origin = format!("https://{host_hdr}");
    let zip = pack::build_client_pack_zip(&c, &dll_bytes, &origin);
    (
        [
            (header::CONTENT_TYPE, "application/zip"),
            (header::CONTENT_DISPOSITION, "attachment; filename=\"JonsPatch.zip\""),
            (header::CACHE_CONTROL, "no-store"),
        ],
        zip,
    )
        .into_response()
}

fn client_reports_dir(c: &Config) -> PathBuf {
    c.ark_dir.join("client-reports")
}

fn store_client_report(dir: &std::path::Path, body: &[u8]) -> Result<String, (StatusCode, &'static str)> {
    if body.len() > 256 * 1024 {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "report exceeds 256 KB limit"));
    }
    let mut v: Value = serde_json::from_slice(body).map_err(|_| (StatusCode::BAD_REQUEST, "invalid JSON report"))?;
    let Some(obj) = v.as_object_mut() else {
        return Err((StatusCode::BAD_REQUEST, "report must be a JSON object"));
    };
    let sid = obj
        .get("session_id")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if sid.len() < 4 || sid.len() > 40 || !sid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err((StatusCode::BAD_REQUEST, "invalid session_id"));
    }
    obj.insert("received_at".into(), Value::String(stamp()));
    std::fs::create_dir_all(dir).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "could not create report dir"))?;
    let dst = dir.join(format!("{sid}.json"));
    let tmp = dir.join(format!("{sid}.json.tmp"));
    let bytes = serde_json::to_vec(&v).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "serialize failed"))?;
    std::fs::write(&tmp, bytes).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "write failed"))?;
    let _ = std::fs::rename(&tmp, &dst);

    // Keep at most 100 reports so disk stays tiny.
    if let Ok(rd) = std::fs::read_dir(dir) {
        let mut files: Vec<(SystemTime, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if p.extension().and_then(|s| s.to_str()) != Some("json") {
                    return None;
                }
                let mt = e.metadata().ok()?.modified().ok()?;
                Some((mt, p))
            })
            .collect();
        if files.len() > 100 {
            files.sort_by_key(|(mt, _)| *mt);
            for (_, old) in files.iter().take(files.len() - 100) {
                let _ = std::fs::remove_file(old);
            }
        }
    }
    Ok(sid)
}

fn load_recent_client_reports(dir: &std::path::Path, limit: usize) -> Vec<Value> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(SystemTime, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                return None;
            }
            let mt = e.metadata().ok()?.modified().ok()?;
            Some((mt, p))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .take(limit)
        .filter_map(|(_, p)| std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()))
        .collect()
}

async fn upload_client_report(State(app): State<Shared>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    let c = app.cfg();
    let expected = pack::telemetry_token(&c);
    let got = h
        .get("x-ark-report-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if got != expected {
        return err(StatusCode::UNAUTHORIZED, "invalid report token");
    }
    match store_client_report(&client_reports_dir(&c), &body) {
        Ok(sid) => Json(json!({ "ok": true, "session_id": sid })).into_response(),
        Err((code, msg)) => err(code, msg),
    }
}

/// A batch of the client DLL's 10-second stretches (fps, what limited them, where the
/// player was), posted during play; same token as the end-of-session report.
async fn upload_client_timeline(State(app): State<Shared>, h: HeaderMap, body: axum::body::Bytes) -> Response {
    let c = app.cfg();
    let got = h.get("x-ark-report-token").and_then(|v| v.to_str().ok()).map(str::trim).unwrap_or("");
    if got != pack::telemetry_token(&c) {
        return err(StatusCode::UNAUTHORIZED, "invalid report token");
    }
    match analytics::store_timeline(&c, &body) {
        Ok(sid) => Json(json!({ "ok": true, "session_id": sid })).into_response(),
        Err(msg) => err(StatusCode::BAD_REQUEST, msg),
    }
}

#[derive(serde::Deserialize)]
struct AnalyticsQuery {
    days: Option<u32>,
    testmap: Option<String>,
}

async fn analytics_view(State(app): State<Shared>, h: HeaderMap, Query(q): Query<AnalyticsQuery>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let testmap = q.testmap.filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    let days = q.days.unwrap_or(30);
    match tokio::task::spawn_blocking(move || analytics::build(&c, days, testmap.as_deref())).await {
        Ok(v) => Json(v).into_response(),
        Err(_) => err(StatusCode::INTERNAL_SERVER_ERROR, "analytics failed"),
    }
}

/// Reads a map's live `arkfix` / `livemods` hot-swap receipts, pending rollout change,
/// and last known-good manifest for read-only display in `/api/diagnostics`.
fn read_map_runtime_status(map_dir: &std::path::Path, gate_dir: &std::path::Path, map: &str) -> Value {
    let read_json = |p: std::path::PathBuf| -> Option<Value> {
        std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok())
    };
    let arkfix = read_json(map_dir.join("arkfix-loaded.json"));
    let livemods = read_json(map_dir.join("livemods-loaded.json"));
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

async fn diagnostics(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    // VPS memory, load, and disk summary (best-effort on Linux)
    let loadavg = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let mut mem_total_mb = 0u64;
    let mut mem_avail_mb = 0u64;
    let mut swap_used_mb = 0u64;
    if let Ok(mi) = std::fs::read_to_string("/proc/meminfo") {
        let mut swap_total = 0u64;
        let mut swap_free = 0u64;
        for line in mi.lines() {
            let kb = |l: &str| l.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            if line.starts_with("MemTotal:") {
                mem_total_mb = kb(line) / 1024;
            } else if line.starts_with("MemAvailable:") {
                mem_avail_mb = kb(line) / 1024;
            } else if line.starts_with("SwapTotal:") {
                swap_total = kb(line) / 1024;
            } else if line.starts_with("SwapFree:") {
                swap_free = kb(line) / 1024;
            }
        }
        swap_used_mb = swap_total.saturating_sub(swap_free);
    }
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
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(String::from)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let map_dir = c2.map_dir(&info.map);
            let server_diag = std::fs::read_to_string(map_dir.join("server-diag.jsonl"))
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
            "mem_total_mb": mem_total_mb,
            "mem_used_mb": mem_total_mb.saturating_sub(mem_avail_mb),
            "swap_used_mb": swap_used_mb,
            "disk_free_gb": disk_free_gb,
        },
        "maps": maps,
        "client_reports": client_reports,
    }))
    .into_response()
}

async fn page() -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Html(include_str!("../static/dist/index.html"))).into_response()
}

// ---------------------------------------------------------------------------
// Unified Multi-Game Hub API (/api/hub/*) powered by Pelican + Wings
// ---------------------------------------------------------------------------

async fn hub_overview(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return Json(json!({
            "enabled": false,
            "node": Value::Null,
            "servers": [],
        }))
        .into_response();
    };
    match pelican::fetch_overview(pcfg).await {
        Ok((node, servers)) => Json(json!({
            "enabled": true,
            "node": node,
            "servers": servers,
        }))
        .into_response(),
        Err(e) => Json(json!({
            "enabled": true,
            "error": e,
            "node": Value::Null,
            "servers": [],
        }))
        .into_response(),
    }
}

async fn hub_eggs(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::list_eggs(pcfg).await {
        Ok(eggs) => Json(json!({ "eggs": eggs })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

async fn hub_egg_index(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::fetch_egg_index(pcfg).await {
        Ok(items) => Json(json!({ "items": items })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
struct ImportEggReq {
    url: String,
}

async fn hub_import_egg(State(app): State<Shared>, h: HeaderMap, Json(body): Json<ImportEggReq>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if s.role != Role::Owner {
        return err(StatusCode::FORBIDDEN, "Only the owner can import game templates");
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::import_egg_from_url(pcfg, &body.url).await {
        Ok(v) => {
            app.audit(&s, &format!("import game template {}", body.url));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn hub_create_server(
    State(app): State<Shared>,
    h: HeaderMap,
    Json(body): Json<pelican::CreateServerReq>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if s.role != Role::Owner {
        return err(StatusCode::FORBIDDEN, "Only the owner can create new game servers");
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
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

async fn hub_delete_server(State(app): State<Shared>, h: HeaderMap, UrlPath(id): UrlPath<u64>) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if s.role != Role::Owner {
        return err(StatusCode::FORBIDDEN, "Only the owner can delete game servers");
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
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

async fn hub_server_detail(State(app): State<Shared>, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::server_detail(pcfg, &id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
struct PowerReq {
    signal: String,
}

async fn hub_server_power(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<PowerReq>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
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
struct HubCmdReq {
    command: String,
}

async fn hub_server_command(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<HubCmdReq>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if s.role != Role::Owner && !app.cfg().friends_can_use_console {
        return err(StatusCode::FORBIDDEN, "Console access is owner-only");
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::server_command(pcfg, &id, &body.command).await {
        Ok(v) => {
            app.audit(&s, &format!("game server {id} cmd: {}", body.command.trim()));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

async fn hub_server_ws(State(app): State<Shared>, h: HeaderMap, UrlPath(id): UrlPath<String>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::server_websocket(pcfg, &id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
struct VarReq {
    key: String,
    value: String,
}

async fn hub_server_variable(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<VarReq>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if s.role != Role::Owner {
        return err(StatusCode::FORBIDDEN, "Only the owner can edit server startup variables");
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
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
struct DirQuery {
    #[serde(default)]
    directory: String,
}

async fn hub_server_files(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<DirQuery>,
) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::server_list_files(pcfg, &id, &q.directory).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
struct FileQuery {
    file: String,
}

async fn hub_server_file_read(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<FileQuery>,
) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::server_read_file(pcfg, &id, &q.file).await {
        Ok(content) => Json(json!({ "file": q.file, "content": content })).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Deserialize)]
struct FileWriteReq {
    file: String,
    content: String,
}

async fn hub_server_file_write(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<FileWriteReq>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if s.role != Role::Owner {
        return err(StatusCode::FORBIDDEN, "Only the owner can edit server files");
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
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
struct BackupCreateReq {
    #[serde(default)]
    name: Option<String>,
}

async fn hub_server_backup_create(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<BackupCreateReq>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::server_create_backup(pcfg, &id, body.name.as_deref()).await {
        Ok(v) => {
            app.audit(&s, &format!("game server {id} backup"));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

async fn hub_server_backup_delete(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath((id, backup_uuid)): UrlPath<(String, String)>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if s.role != Role::Owner {
        return err(StatusCode::FORBIDDEN, "Only the owner can delete backups");
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::server_delete_backup(pcfg, &id, &backup_uuid).await {
        Ok(v) => {
            app.audit(&s, &format!("game server {id} delete backup {backup_uuid}"));
            Json(v).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

async fn hub_whitelist_get(State(app): State<Shared>, h: HeaderMap) -> Response {
    let s = match app.session(&h, false) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let c = app.cfg();
    let owner = s.role == Role::Owner;
    let live_maps = app.live_maps.read().unwrap().clone();
    let mut online_players: Vec<Value> = Vec::new();
    for m in &live_maps {
        if let Some(arr) = m["players"].as_array() {
            for p in arr {
                online_players.push(json!({
                    "name": p["name"],
                    "id": p["id"],
                    "map": m["title"],
                }));
            }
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
            "entries": c.ark_whitelist,
            "admins": c.admins,
            "online_players": online_players,
        }
    }))
    .into_response()
}

#[derive(Deserialize)]
struct ArkWhitelistReq {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    add: Option<String>,
    #[serde(default)]
    add_name: Option<String>,
    #[serde(default)]
    remove: Option<String>,
}

async fn hub_whitelist_ark_update(
    State(app): State<Shared>,
    h: HeaderMap,
    Json(body): Json<ArkWhitelistReq>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if s.role != Role::Owner {
        return err(StatusCode::FORBIDDEN, "Only the owner can change the ARK whitelist");
    }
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
        let (steam_id, resolved_name) = match pelican::resolve_steam_player(raw_add).await {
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

    // Apply live via RCON on all currently running ARK maps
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

async fn hub_server_whitelist_get(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
    };
    match pelican::server_whitelist_get(pcfg, &id).await {
        Ok(v) => Json(v).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

async fn hub_server_whitelist_post(
    State(app): State<Shared>,
    h: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Json(body): Json<pelican::GameWhitelistAction>,
) -> Response {
    let s = match app.session(&h, true) {
        Ok(s) => s,
        Err(r) => return r,
    };
    if s.role != Role::Owner {
        return err(StatusCode::FORBIDDEN, "Only the owner can edit game server whitelists");
    }
    let Some(pcfg) = app.pelican.as_ref() else {
        return err(StatusCode::SERVICE_UNAVAILABLE, "Game server engine is not configured");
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

#[derive(Deserialize)]
struct BobQuery {
    q: String,
    #[serde(default)]
    map: String,
}

async fn bob_ask(State(app): State<Shared>, h: HeaderMap, Query(q): Query<BobQuery>) -> Response {
    if let Err(r) = app.session(&h, false) {
        return r;
    }
    let c = app.cfg();
    let map = if q.map.is_empty() { "TheIsland" } else { q.map.as_str() };
    let lines = bob::answer(&c, map, &q.q);
    Json(json!({ "map": map, "query": q.q, "lines": lines })).into_response()
}

/// Watches in-game chat (`GetChat` over localhost RCON) on any map with >=1 player online
/// and replies to `@bob <question>` in <0.5 s with zero LLM calls and live server rates.
fn spawn_bob_chat_watcher(app: Shared) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(400));
        loop {
            tick.tick().await;
            let active_maps: Vec<String> = {
                let guard = app.live_maps.read().unwrap();
                guard
                    .iter()
                    .filter(|m| {
                        m["state"].as_str() == Some("online")
                            && m["players"].as_array().is_some_and(|p| !p.is_empty())
                    })
                    .filter_map(|m| m["map"].as_str().map(String::from))
                    .collect()
            };
            if active_maps.is_empty() {
                continue;
            }
            let c = app.cfg();
            let mut tasks = Vec::with_capacity(active_maps.len());
            for map in active_maps {
                let c2 = c.clone();
                tasks.push(tokio::spawn(async move {
                    let Ok(raw) = server::rcon(&c2, &map, "GetChat").await else {
                        return;
                    };
                    for line in raw.lines() {
                        if let Some((_who, question)) = bob::parse_chat_trigger(line) {
                            let reply_lines = bob::format_chat_lines(bob::answer(&c2, &map, &question));
                            for out in reply_lines {
                                let _ = server::rcon(&c2, &map, &format!("ServerChat {out}")).await;
                            }
                        }
                    }
                }));
            }
            for t in tasks {
                let _ = t.await;
            }
        }
    });
}

async fn app_js() -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        include_str!("../static/dist/assets/app.js"),
    )
        .into_response()
}

async fn app_css() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        include_str!("../static/dist/assets/app.css"),
    )
        .into_response()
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
                owner_emails: vec![],
                friend_emails: vec![],
                allow_password_login: None,
                friends_can_use_console: true,
                game: config::Game::new(random_password().replace('-', "")[..8].to_string(), random_token(12)),
                maps: config::DEFAULT_MAPS.iter().map(|m| m.to_string()).collect(),
                custom_maps: vec![],
                mods: vec![],
                admins: vec![],
                ark_whitelist_enabled: false,
                ark_whitelist: vec![],
                settings: Default::default(),
                map_settings: Default::default(),
                templates: vec![],
                extra_ini: Default::default(),
            };
            c.save(&path).unwrap_or_else(|e| panic!("{e}"));
            println!("owner password: {owner}\nfriend password: {friend}\njoin password: {}", c.game.server_password);
        }
        Some("supervise") => {
            let c = Config::load(&path).unwrap_or_else(|e| panic!("{e}"));
            if a.get(1).map(String::as_str) == Some("--testmap") {
                let name = a.get(2).unwrap_or_else(|| {
                    eprintln!("usage: ark supervise --testmap <name>");
                    std::process::exit(2);
                });
                handover::supervise_testmap(&c, name);
            }
            let map = a.get(1).unwrap_or_else(|| {
                eprintln!("usage: ark supervise <map>");
                std::process::exit(2);
            });
            handover::supervise(&c, map);
        }
        Some("split-save") => {
            let a: Vec<String> = std::env::args().skip(2).collect();
            let (Some(src), Some(warm), Some(delta)) = (a.first(), a.get(1), a.get(2)) else {
                eprintln!("usage: ark split-save <src.ark> <warm.ark|-> <delta.ark|->");
                std::process::exit(2);
            };
            let warm_opt = (warm != "-").then(|| std::path::Path::new(warm));
            let delta_opt = (delta != "-").then(|| std::path::Path::new(delta));
            let t0 = Instant::now();
            match arksplit::split_save(std::path::Path::new(src), warm_opt, delta_opt) {
                Ok(st) => println!(
                    "split in {:.1} ms: total={} warm={} delta={} ({} bytes)",
                    t0.elapsed().as_secs_f64() * 1000.0,
                    st.total_objects,
                    st.warm_objects,
                    st.delta_objects,
                    st.delta_bytes
                ),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Some("unpack-mod") => {
            // ark unpack-mod <id> <workshop download dir> <Content/Mods dir>: what a live
            // install does after SteamCMD; also how its output is checked against the
            // server's own installer.
            let a: Vec<String> = std::env::args().skip(2).collect();
            let (Some(id), Some(src), Some(dst)) = (a.first().and_then(|s| s.parse().ok()), a.get(1), a.get(2)) else {
                eprintln!("usage: ark unpack-mod <id> <workshop dir> <mods dir>");
                std::process::exit(2);
            };
            match modinstall::unpack(std::path::Path::new(src), std::path::Path::new(dst), id) {
                Ok(n) => println!("{n} files"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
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
            let google: Option<GoogleOAuth> = std::fs::read_to_string(c.ark_dir.join("google-oauth.json"))
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok());
            if google.is_some() {
                println!("Google Sign-In enabled");
            }
            let pelican = pelican::PelicanConfig::load(&c.ark_dir);
            if pelican.is_some() {
                println!("Pelican + Wings multi-game engine enabled");
            }
            let sessions = std::fs::read_to_string(c.ark_dir.join("sessions.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            let app = Arc::new(App {
                path,
                token,
                google,
                pelican,
                cfg: RwLock::new(c),
                sessions: Mutex::new(sessions),
                oauth_states: Mutex::default(),
                failures: Mutex::default(),
                events: tokio::sync::broadcast::channel(64).0,
                live_maps: RwLock::new(Vec::new()),
                poll_nudge: tokio::sync::Notify::new(),
                shutdown: tokio::sync::watch::channel(false).0,
            });
            spawn_status_poller(app.clone());
            spawn_bob_chat_watcher(app.clone());
            let shutdown_tx = app.shutdown.clone();
            let routes = Router::new()
                .route("/", get(page))
                .route("/access", get(page))
                .route("/ark", get(page))
                .route("/server/{id}", get(page))
                .route("/assets/app.js", get(app_js))
                .route("/assets/app.css", get(app_css))
                .route("/icons/{file}", get(serve_icon))
                .route("/maps-art/{file}", get(serve_map_art))
                .route("/auth/google", get(google_start))
                .route("/auth/google/callback", get(google_callback))
                .route("/internal/dynamic-config", get(internal_dynamic_config))
                .route("/api/auth/info", get(auth_info))
                .route("/api/login", post(login))
                .route("/api/logout", post(logout))
                .route("/api/events", get(events_stream))
                .route("/api/status", get(status))
                .route("/api/map/{map}/dinos", get(map_dinos))
                .route("/api/map/{map}/{what}", post(map_action))
                .route("/api/cluster/{what}", post(cluster_action))
                .route("/api/console", post(console))
                .route("/api/broadcast", post(broadcast))
                .route("/api/player/{what}", post(player))
                .route("/api/workshop", post(workshop))
                .route("/api/workshop/search", get(workshop_search))
                .route("/api/mods/status", get(mods_status))
                .route("/api/settings", get(get_settings).put(put_settings))
                .route("/api/access", post(update_access))
                .route("/api/templates", post(save_template))
                .route("/api/templates/{id}/delete", post(delete_template))
                .route("/api/client/info", get(client_info))
                .route("/api/client/dll", get(client_dll))
                .route("/api/client/pack.zip", get(client_pack_zip))
                .route("/api/client/jonspatch.zip", get(client_pack_zip))
                .route("/api/client/payload/latest", get(client_payload_latest))
                .route("/api/client/payload/v/{ver}/manifest", get(client_payload_manifest))
                .route("/api/client/payload/v/{ver}/dll", get(client_payload_dll))
                .route("/api/client/status", post(upload_client_status))
                .route("/api/client-report", post(upload_client_report))
                .route("/api/client-timeline", post(upload_client_timeline))
                .route("/api/analytics", get(analytics_view))
                .route("/api/backups", get(backups))
                .route("/api/backups/{name}/{what}", post(backup_action))
                .route("/api/logs", get(logs))
                .route("/api/gate", get(gate_status))
                .route("/api/diagnostics", get(diagnostics))
                .route("/api/bob", get(bob_ask))
                .route("/api/passwords", post(passwords))
                .route("/api/hub/overview", get(hub_overview))
                .route("/api/hub/eggs", get(hub_eggs))
                .route("/api/hub/egg-index", get(hub_egg_index))
                .route("/api/hub/eggs/import", post(hub_import_egg))
                .route("/api/hub/servers", post(hub_create_server))
                .route("/api/hub/servers/{id}", delete(hub_delete_server))
                .route("/api/hub/servers/{id}/detail", get(hub_server_detail))
                .route("/api/hub/servers/{id}/power", post(hub_server_power))
                .route("/api/hub/servers/{id}/command", post(hub_server_command))
                .route("/api/hub/servers/{id}/websocket", get(hub_server_ws))
                .route("/api/hub/servers/{id}/variable", put(hub_server_variable))
                .route("/api/hub/servers/{id}/files", get(hub_server_files))
                .route("/api/hub/servers/{id}/files/content", get(hub_server_file_read))
                .route("/api/hub/servers/{id}/files/write", post(hub_server_file_write))
                .route("/api/hub/servers/{id}/backups", post(hub_server_backup_create))
                .route("/api/hub/servers/{id}/backups/{backup_uuid}", delete(hub_server_backup_delete))
                .route("/api/hub/whitelist", get(hub_whitelist_get))
                .route("/api/hub/whitelist/ark", put(hub_whitelist_ark_update))
                .route("/api/hub/servers/{id}/whitelist", get(hub_server_whitelist_get).post(hub_server_whitelist_post))
                .with_state(app);
            let l = tokio::net::TcpListener::bind(&listen).await.unwrap_or_else(|e| panic!("{listen}: {e}"));
            println!("ark panel on http://{listen}");
            #[cfg(unix)]
            let shutdown = async move {
                let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
                term.recv().await;
                server::jobs_finished().await;
                let _ = shutdown_tx.send(true);
            };
            #[cfg(not(unix))]
            let shutdown = async move {
                let _ = tokio::signal::ctrl_c().await;
                server::jobs_finished().await;
                let _ = shutdown_tx.send(true);
            };
            axum::serve(l, routes).with_graceful_shutdown(shutdown).await.unwrap();
        }
        _ => {
            // Everything else is the command line; it talks to the running panel.
            // `ark restart X | tail -2` closes stdout early: exit quietly like other Unix
            // tools instead of panicking in println! (Rust ignores SIGPIPE by default).
            #[cfg(unix)]
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            }
            let args = a.clone();
            let r = tokio::task::spawn_blocking(move || cli::run(&args, &path)).await.unwrap();
            if let Err(e) = r {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_for_email_reflects_live_access_list_changes() {
        let mut cfg = config::tests::sample_config();
        cfg.owner_emails = vec!["owner@example.com".into()];
        cfg.friend_emails = vec!["friend@example.com".into()];
        assert_eq!(role_for_email(&cfg, "OWNER@example.com"), Some(Role::Owner));
        assert_eq!(role_for_email(&cfg, "friend@example.com"), Some(Role::Friend));
        // Demotion and removal take effect immediately.
        cfg.owner_emails.clear();
        cfg.friend_emails.push("owner@example.com".into());
        assert_eq!(role_for_email(&cfg, "owner@example.com"), Some(Role::Friend));
        cfg.friend_emails.retain(|e| e != "friend@example.com");
        assert_eq!(role_for_email(&cfg, "friend@example.com"), None);
    }

    #[test]
    fn store_client_report_validates_session_id_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!("ark-panel-reports-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(store_client_report(&dir, br#"{"session_id":"../evil"}"#).is_err());
        assert!(store_client_report(&dir, br#"{"session_id":"abc"}"#).is_err());
        let ok = store_client_report(
            &dir,
            br#"{"session_id":"67540001-deadbeef","machine":"JON-PC","gpu":"RTX 3070","exit_reason":"clean"}"#,
        );
        assert_eq!(ok.as_deref(), Ok("67540001-deadbeef"));
        let loaded = load_recent_client_reports(&dir, 5);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0]["machine"], "JON-PC");
        assert!(loaded[0]["received_at"].as_str().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_map_runtime_status_reads_receipts_known_good_and_pending() {
        let root = std::env::temp_dir().join(format!("ark-panel-runtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let map_dir = root.join("maps/TheIsland");
        let gate_dir = root.join("gate");
        let good_dir = gate_dir.join("good/TheIsland");
        std::fs::create_dir_all(&map_dir).unwrap();
        std::fs::create_dir_all(&good_dir).unwrap();

        // Missing files return clean nulls.
        let empty = read_map_runtime_status(&map_dir, &gate_dir, "TheIsland");
        assert!(empty["arkfix"].is_null());
        assert!(empty["livemods"].is_null());
        assert!(empty["known_good"].is_null());
        assert!(empty["pending"].is_null());

        std::fs::write(
            map_dir.join("arkfix-loaded.json"),
            r#"{"sha256":"a1b2c3d4e5f60000","gen":3,"pid":4242,"ok":true,"hooks":32,"taps":8,"hot_swap":true,"hot_swapped":true,"swap_ms":36.2,"ticks":900,"at":1796600100}"#,
        )
        .unwrap();
        std::fs::write(
            map_dir.join("livemods-loaded.json"),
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
}

