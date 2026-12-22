//! New people who ask for a game server of their own. Signing up gives a `ark_visitor`
//! cookie that only these routes read: it is not a session and opens nothing else.
//! Nothing is charged and nothing is made automatically; an Owner of everything reads the
//! requests. Off unless `signups_on`.
use crate::auth::{self, SESSION_SECS};
use crate::people;
use crate::state::{App, Shared, err};
use crate::util;
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Mutex;

/// The one list of games, shared with the website.
const CATALOG: &str = include_str!("../web/src/lib/games.json");
const PLAYERS: [&str; 4] = ["1–4", "5–10", "11–20", "More than 20"];
const MAX_OPEN_EACH: usize = 5;
const MAX_REQUESTS: usize = 500;
const MAX_VISITORS: usize = 1000;

/// Serialises every read-then-write of the store.
static STORE: Mutex<()> = Mutex::new(());

#[derive(Default, Serialize, Deserialize)]
struct Store {
    /// Keyed by the hash of the cookie, so the file alone signs nobody in.
    visitors: BTreeMap<String, Visitor>,
    requests: Vec<Ask>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Visitor {
    name: String,
    email: String,
    since: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct Ask {
    id: String,
    game: String,
    server_name: String,
    players: String,
    note: String,
    from: String,
    email: String,
    at: u64,
    open: bool,
}

struct Who {
    name: String,
    email: String,
    visitor: bool,
    owns_everything: bool,
}

fn path(app: &App) -> std::path::PathBuf {
    app.cfg().ark_dir.join("rent.json")
}

fn load(app: &App) -> Result<Store, String> {
    match std::fs::read(path(app)) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("rent.json is unreadable: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Store::default()),
        Err(e) => Err(e.to_string()),
    }
}

/// Holds the lock across `f`; an error from `f` writes nothing.
fn edit<T>(app: &App, f: impl FnOnce(&mut Store) -> Result<T, String>) -> Result<T, String> {
    let _held = STORE.lock().unwrap_or_else(|p| p.into_inner());
    let mut s = load(app)?;
    let out = f(&mut s)?;
    let file = path(app);
    let tmp = file.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&s).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
    Ok(out)
}

fn key(token: &str) -> String {
    util::base64url(&util::sha256(token.as_bytes()))
}

fn visitor(app: &App, h: &HeaderMap) -> Option<Visitor> {
    let token = auth::cookie_val(h, "ark_visitor");
    if token.is_empty() {
        return None;
    }
    let s = load(app).ok()?;
    s.visitors.get(&key(&token)).filter(|v| util::now_unix() < v.since + SESSION_SECS).cloned()
}

/// Records a new person with a verified address and returns the cookie for their browser.
pub fn sign_up(app: &App, email: &str, name: &str) -> Result<String, String> {
    let token = util::random_token(32);
    edit(app, |s| {
        let now = util::now_unix();
        s.visitors.retain(|_, v| now < v.since + SESSION_SECS && v.email != email);
        while s.visitors.len() >= MAX_VISITORS {
            let oldest = s.visitors.iter().min_by_key(|(_, v)| v.since).map(|(k, _)| k.clone());
            s.visitors.remove(&oldest.unwrap_or_default());
        }
        s.visitors.insert(key(&token), Visitor { name: name.into(), email: email.into(), since: now });
        Ok(())
    })?;
    Ok(format!("ark_visitor={token}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={SESSION_SECS}"))
}

pub fn sign_out(app: &App, h: &HeaderMap) {
    let token = auth::cookie_val(h, "ark_visitor");
    if !token.is_empty() {
        let _ = edit(app, |s| {
            s.visitors.remove(&key(&token));
            Ok(())
        });
    }
}

/// A signed-in person or a visitor. `changing` requests must carry `X-Ark-Panel`.
fn who(app: &App, h: &HeaderMap, changing: bool) -> Result<Who, Response> {
    if !app.cfg().signups_on {
        return Err(err(StatusCode::NOT_FOUND, "renting is not open"));
    }
    match app.signed_in(h, changing) {
        Ok(s) => Ok(Who { owns_everything: people::owns_everything(&s.grants), email: s.email.unwrap_or_default(), name: s.name, visitor: false }),
        Err(refused) => match visitor(app, h) {
            Some(v) if !changing || h.contains_key("x-ark-panel") => Ok(Who { name: v.name, email: v.email, visitor: true, owns_everything: false }),
            _ => Err(refused),
        },
    }
}

fn mine(a: &Ask, w: &Who) -> bool {
    !w.email.is_empty() && a.email == w.email
}

/// `GET /api/rent`: your own requests; everyone's too for an Owner of everything.
pub async fn overview(State(app): State<Shared>, h: HeaderMap) -> Response {
    let w = match who(&app, &h, false) {
        Ok(w) => w,
        Err(r) => return r,
    };
    let s = match load(&app) {
        Ok(s) => s,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let own: Vec<&Ask> = s.requests.iter().rev().filter(|a| a.open && mine(a, &w)).collect();
    let all: Option<Vec<&Ask>> = w.owns_everything.then(|| s.requests.iter().filter(|a| a.open).collect());
    Json(json!({ "name": w.name, "email": w.email, "visitor": w.visitor, "mine": own, "all": all })).into_response()
}

#[derive(Deserialize)]
pub struct NewAsk {
    game: String,
    server_name: String,
    players: String,
    #[serde(default)]
    note: String,
}

fn tidy(s: &str, max: usize) -> Option<String> {
    let s = s.trim();
    (s.chars().count() <= max && !s.chars().any(|c| c.is_control() && c != '\n')).then(|| s.to_string())
}

fn is_a_game(id: &str) -> bool {
    serde_json::from_str::<Vec<Value>>(CATALOG).unwrap_or_default().iter().any(|g| g["id"] == id)
}

/// `POST /api/rent/request`
pub async fn request(State(app): State<Shared>, h: HeaderMap, Json(b): Json<NewAsk>) -> Response {
    let w = match who(&app, &h, true) {
        Ok(w) => w,
        Err(r) => return r,
    };
    let bad = |m: &str| err(StatusCode::BAD_REQUEST, m);
    if w.email.is_empty() {
        return bad("Sign in with Google so there's an address to answer");
    }
    if !is_a_game(&b.game) {
        return bad("Pick a game from the list");
    }
    if !PLAYERS.contains(&b.players.as_str()) {
        return bad("Pick how many people will play");
    }
    let (Some(server_name), Some(note)) = (tidy(&b.server_name, 40).filter(|n| !n.is_empty() && !n.contains('\n')), tidy(&b.note, 500)) else {
        return bad("Give the server a name up to 40 letters, and keep the note under 500");
    };
    let ask = Ask { id: util::random_token(8), game: b.game, server_name, players: b.players, note, from: w.name.clone(), email: w.email.clone(), at: util::now_unix(), open: true };
    let added = edit(&app, |s| {
        let open = |a: &&Ask| a.open && a.email == ask.email;
        if s.requests.iter().filter(open).any(|a| a.game == ask.game) {
            return Err("You've already asked for this game".into());
        }
        if s.requests.iter().filter(open).count() >= MAX_OPEN_EACH {
            return Err("You have five requests waiting. Cancel one first".into());
        }
        while s.requests.len() >= MAX_REQUESTS {
            let done = s.requests.iter().position(|a| !a.open).ok_or("Too many requests are waiting. Try again later")?;
            s.requests.remove(done);
        }
        s.requests.push(ask.clone());
        Ok(())
    });
    match added {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => bad(&e),
    }
}

#[derive(Deserialize)]
pub struct Close {
    id: String,
}

/// `POST /api/rent/close`: cancel your own, or (Owner of everything) clear anyone's.
pub async fn close(State(app): State<Shared>, h: HeaderMap, Json(b): Json<Close>) -> Response {
    let w = match who(&app, &h, true) {
        Ok(w) => w,
        Err(r) => return r,
    };
    let done = edit(&app, |s| {
        let a = s.requests.iter_mut().find(|a| a.id == b.id && (w.owns_everything || mine(a, &w))).ok_or("No such request")?;
        a.open = false;
        Ok(())
    });
    match done {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => err(StatusCode::NOT_FOUND, e),
    }
}

/// Signing up without Google exists only on a dev copy: no Google sign-in configured, a
/// loopback listener and host, and a caller on this machine.
pub fn test_signup_allowed(app: &App, h: &HeaderMap) -> bool {
    let c = app.cfg();
    c.signups_on && auth::dev_test_user_allowed(&c.listen, &c.public_host, app.google.is_some()).is_ok() && auth::client_ip(h).is_loopback()
}

#[derive(Deserialize)]
pub struct TestSignup {
    name: String,
    email: String,
}

/// `POST /api/rent/test-signup` (dev copy only).
pub async fn test_signup(State(app): State<Shared>, h: HeaderMap, Json(b): Json<TestSignup>) -> Response {
    if !test_signup_allowed(&app, &h) || !h.contains_key("x-ark-panel") {
        return err(StatusCode::NOT_FOUND, "not available");
    }
    let email = b.email.trim().to_ascii_lowercase();
    let Some(name) = tidy(&b.name, 40).filter(|n| !n.is_empty() && email.contains('@') && email.len() <= 120) else {
        return err(StatusCode::BAD_REQUEST, "name and email");
    };
    match sign_up(&app, &email, &name) {
        Ok(cookie) => ([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
