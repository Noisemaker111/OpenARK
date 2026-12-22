//! Google OAuth2/PKCE, password login, signed session cookies, and owner/friend role checks.
use crate::api::{ApiError, CmdResult, Ctx};
use crate::config::Config;
use crate::people::{self, Grant, Person};
use crate::http;
use crate::state::{App, Shared, err};
use crate::util;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::time::{Duration, Instant};

pub use crate::people::Role;

/// A signed-in browser. Kept in sessions.json so a website restart (every deploy)
/// signs nobody out.
#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub name: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub picture: Option<String>,
    /// On the ARK cluster (or the server a hub request is about), set for each request.
    /// Stored only to know which shared password a password session used.
    pub role: Role,
    /// Unix seconds; a session lasts 30 days from sign-in, like its cookie.
    pub since: u64,
    /// The entry in `people` this browser signed in as; none for password and token sign-ins.
    #[serde(default)]
    pub person: Option<String>,
    /// What that person may do, read from the live list on every request.
    #[serde(skip)]
    pub grants: Vec<Grant>,
}

#[derive(Clone, Deserialize)]
pub struct GoogleOAuth {
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uri: String,
}

pub const SESSION_SECS: u64 = 30 * 86400;

pub fn hash_password(pw: &str) -> String {
    let salt = SaltString::generate(&mut argon2::password_hash::rand_core::OsRng);
    argon2::Argon2::default().hash_password(pw.as_bytes(), &salt).unwrap().to_string()
}

pub fn verify_password(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| argon2::Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

pub fn cookie_val(h: &HeaderMap, key: &str) -> String {
    let prefix = format!("{key}=");
    h.get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|kv| kv.trim().strip_prefix(&prefix))
        .unwrap_or("")
        .to_string()
}

pub fn session_token(h: &HeaderMap) -> String {
    cookie_val(h, "ark_session")
}

pub fn password_login_allowed(app: &App, c: &Config) -> bool {
    match c.allow_password_login {
        Some(v) => v,
        None => app.google.is_none(),
    }
}

/// The caller's address: Caddy's X-Forwarded-For when the request came through it.
pub fn client_ip(h: &HeaderMap) -> IpAddr {
    h.get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(IpAddr::from([127, 0, 0, 1]))
}

/// `GET /api/me`: the signed-in person and what they were given, whichever servers that is.
pub async fn me(State(app): State<Shared>, h: HeaderMap) -> Response {
    match app.signed_in(&h, false) {
        Ok(s) => Json(json!({ "name": s.name, "role": s.role.name(), "grants": s.grants, "own": people::owns_everything(&s.grants), "ark": people::role_on(&s.grants, people::ARK).is_some() })).into_response(),
        Err(r) => r,
    }
}

pub async fn auth_info(State(app): State<Shared>, h: HeaderMap) -> Response {
    let test_signup = crate::rent::test_signup_allowed(&app, &h);
    let c = app.cfg();
    Json(json!({
        "google": app.google.is_some(),
        "password": password_login_allowed(&app, &c),
        "dev_test_user": app.dev_test_user,
        "signups": c.signups_on,
        "test_signup": test_signup,
        "cluster": c.game.session_name,
    }))
    .into_response()
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    h == "localhost" || h == "127.0.0.1" || h == "::1"
}

/// Dev-only test-user mode is strictly forbidden whenever Google OAuth is configured,
/// the listener is non-loopback, or `public_host` is not a local/test host.
pub fn dev_test_user_allowed(listen: &str, public_host: &str, has_google_oauth: bool) -> Result<(), &'static str> {
    if has_google_oauth {
        return Err("ARK_DEV_TEST_USER cannot be enabled when google-oauth.json is present");
    }
    let listen_host = if let Some(rest) = listen.trim().strip_prefix('[') {
        rest.split_once(']').map(|(h, _)| h).unwrap_or("")
    } else {
        listen.trim().rsplit_once(':').map(|(h, _)| h).unwrap_or(listen.trim())
    };
    if !is_loopback_host(listen_host) {
        return Err("ARK_DEV_TEST_USER requires a loopback listen address (127.0.0.1, localhost, or [::1])");
    }
    let pub_host = public_host.trim().to_ascii_lowercase();
    if pub_host.contains("noisemakerjon.com")
        || !(is_loopback_host(&pub_host) || pub_host.ends_with(".local") || pub_host.ends_with(".test"))
    {
        return Err("ARK_DEV_TEST_USER requires a loopback or .local/.test public_host (never a live site)");
    }
    Ok(())
}

pub async fn google_start(State(app): State<Shared>) -> Response {
    let Some(g) = app.google.as_ref() else {
        return err(StatusCode::NOT_FOUND, "Google sign-in is not configured");
    };
    let state = util::random_token(24);
    let verifier = util::random_token(32);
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
pub struct OAuthCallback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

fn auth_error_page(title: &str, msg: &str) -> Response {
    (StatusCode::FORBIDDEN, auth_page(title, msg)).into_response()
}

fn auth_page(title: &str, msg: &str) -> Html<String> {
    Html(format!(
        "<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>{title}</title>\
         <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#0b0e12;color:#e6edf3;font:14px/1.5 system-ui,sans-serif;padding:20px}}\
         main{{max-width:440px;background:#12171e;border:1px solid #232d39;border-radius:10px;padding:24px}}\
         h1{{font:600 1.25rem system-ui,sans-serif;margin:0 0 8px}}p{{color:#8b98a8;margin:0 0 18px}}a{{display:inline-block;padding:8px 14px;border-radius:6px;background:#22d3ee;color:#0b0e12;font-weight:600;text-decoration:none}}</style></head>\
         <body><main><h1>{title}</h1><p>{msg}</p><a href='/'>Back to sign in</a></main></body></html>"
    ))
}

pub async fn google_callback(State(app): State<Shared>, h: HeaderMap, Query(q): Query<OAuthCallback>) -> Response {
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
    let display_name = uv["name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&email)
        .chars()
        .take(48)
        .collect::<String>();
    let picture = uv["picture"].as_str().map(String::from);

    let invite = cookie_val(&h, "ark_invite");
    let person = match sign_in_person(&app, &invite, &email) {
        Ok(p) => p,
        // Someone new can make an account to ask for a server. It is not a session.
        Err(_) if invite.is_empty() && app.cfg().signups_on => {
            return match crate::rent::sign_up(&app, &email, &display_name) {
                Ok(cookie) => ([(header::SET_COOKIE, cookie)], Redirect::temporary("/")).into_response(),
                Err(why) => auth_error_page("Sign-up failed", &html_escape(&why)),
            };
        }
        Err(why) => return auth_error_page("Not on the access list", &format!("Signed in as <b>{}</b>. {why}", html_escape(&email))),
    };
    let name = if person.name.is_empty() { display_name } else { person.name.clone() };
    let (token, s) = new_session(name, Some(email.clone()), picture, person.role(), Some(person.id.clone()));
    app.audit(&s, &format!("signed in with Google ({email})"));
    app.edit_sessions(|m| {
        m.insert(token.clone(), s);
    });
    let mut headers = HeaderMap::new();
    headers.append(header::SET_COOKIE, session_cookie(&token).parse().unwrap());
    for gone in ["ark_oauth_state", "ark_invite", "ark_visitor"] {
        headers.append(header::SET_COOKIE, format!("{gone}=; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=0").parse().unwrap());
    }
    (headers, Redirect::temporary("/")).into_response()
}

/// The person a verified Google account signs in as: the one an invite link was made for
/// (which the account is bound to from then on), or the one already listed with that address.
fn sign_in_person(app: &App, invite: &str, email: &str) -> Result<Person, String> {
    let c = app.cfg();
    if !invite.is_empty() && people::invited(&c, invite).is_some() {
        // Someone already on the list can still sign in as themselves.
        return use_invite(app, invite, Some(email)).or_else(|why| Person::by_email(&c, email).cloned().ok_or(why));
    }
    Person::by_email(&c, email).cloned().ok_or_else(|| "This account isn't on the list. Ask the server's owner to add it or send you an invite link.".into())
}

fn use_invite(app: &App, invite: &str, email: Option<&str>) -> Result<Person, String> {
    app.edit_access(|c| people::accept(c, invite, email).map_err(String::from))
}

fn new_session(name: String, email: Option<String>, picture: Option<String>, role: Role, person: Option<String>) -> (String, Session) {
    (util::random_token(32), Session { name, email, picture, role, since: util::now_unix(), person, grants: Vec::new() })
}

fn session_cookie(token: &str) -> String {
    format!("ark_session={token}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={SESSION_SECS}")
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn invite_token_ok(t: &str) -> bool {
    t.len() <= 64 && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

const DEAD_LINK: (&str, &str) = ("This link doesn't work any more", "It was already used, or it ran out. Ask for a new one.");

/// `GET /invite/{token}`: who this link is for and one button to take it up.
pub async fn invite_page(State(app): State<Shared>, UrlPath(token): UrlPath<String>) -> Response {
    let c = app.cfg();
    let Some(p) = invite_token_ok(&token).then(|| people::invited(&c, &token)).flatten() else {
        return auth_error_page(DEAD_LINK.0, DEAD_LINK.1);
    };
    let button = if app.google.is_some() { "Continue with Google" } else { "Accept and sign in" };
    let body = format!(
        "Hi <b>{}</b>. You've been made a {} on <b>{}</b>.</p><form method='post' action='/invite/{token}'><button style='padding:10px 18px;border:0;border-radius:6px;background:#22d3ee;color:#0b0e12;font-weight:700;cursor:pointer'>{button}</button></form><p>",
        html_escape(&p.name),
        p.role().name(),
        html_escape(&c.game.session_name),
    );
    ([(header::CACHE_CONTROL, "no-store"), (header::REFERRER_POLICY, "no-referrer")], auth_page("You're invited", &body)).into_response()
}

/// `POST /invite/{token}`: with Google sign-in set up, carries the invite through it;
/// without, the link itself signs the person in, once.
pub async fn invite_accept(State(app): State<Shared>, UrlPath(token): UrlPath<String>) -> Response {
    if !invite_token_ok(&token) || people::invited(&app.cfg(), &token).is_none() {
        return auth_error_page(DEAD_LINK.0, DEAD_LINK.1);
    }
    if app.google.is_some() {
        let cookie = format!("ark_invite={token}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age=600");
        return ([(header::SET_COOKIE, cookie)], Redirect::to("/auth/google")).into_response();
    }
    let person = match use_invite(&app, &token, None) {
        Ok(p) => p,
        Err(why) => return auth_error_page(DEAD_LINK.0, &why),
    };
    let (session, s) = new_session(person.name.clone(), person.email.clone(), None, person.role(), Some(person.id.clone()));
    app.audit(&s, "accepted their invite");
    app.edit_sessions(|m| {
        m.insert(session.clone(), s);
    });
    ([(header::SET_COOKIE, session_cookie(&session))], Redirect::to("/")).into_response()
}

#[derive(Deserialize)]
pub struct Login {
    name: String,
    password: String,
}

pub async fn login(State(app): State<Shared>, h: HeaderMap, Json(l): Json<Login>) -> Response {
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
    let role = if verify_password(&l.password, &c.owner_password) {
        Role::Owner
    } else if verify_password(&l.password, &c.friend_password) {
        Role::Manager
    } else {
        app.failures.lock().unwrap().entry(ip).or_insert((0, Instant::now())).0 += 1;
        return err(StatusCode::UNAUTHORIZED, "wrong password");
    };
    let (token, s) = new_session(name, None, None, role, None);
    app.audit(&s, "signed in");
    app.edit_sessions(|m| {
        m.insert(token.clone(), s);
    });
    ([(header::SET_COOKIE, session_cookie(&token))], Json(json!({ "ok": true }))).into_response()
}

pub async fn logout(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Ok(s) = app.signed_in(&h, true) {
        app.audit(&s, "signed out");
        app.edit_sessions(|m| {
            m.remove(&session_token(&h));
        });
    }
    crate::rent::sign_out(&app, &h);
    let gone = axum::response::AppendHeaders([(header::SET_COOKIE, "ark_session=; Path=/; Max-Age=0"), (header::SET_COOKIE, "ark_visitor=; Path=/; Max-Age=0")]);
    (gone, Json(json!({ "ok": true }))).into_response()
}

/// Sets the owner or friend sign-in password (`password` command). Everyone who signed in
/// with the old one signs in again; the session asking stays signed in.
pub fn change_password(ctx: &Ctx, which: &str, pw: &str) -> CmdResult {
    let role = match which {
        "owner" => Role::Owner,
        "friend" => Role::Manager,
        _ => return Err(ApiError::bad("say owner or friend")),
    };
    if pw.len() < 8 {
        return Err(ApiError::bad("passwords need at least 8 characters"));
    }
    let mut c = ctx.cfg();
    if role == Role::Owner {
        c.owner_password = hash_password(pw);
    } else {
        c.friend_password = hash_password(pw);
    }
    ctx.app.save(c).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    ctx.audit(&format!("changed the {which} password"));
    let mine = ctx.token.clone();
    ctx.app.edit_sessions(|m| m.retain(|t, x| x.role != role || *t == mine));
    Ok(json!({ "ok": true }))
}

/// The older two-list form of access (`access set`): replaces who is an all-server Owner
/// and which other listed addresses are all-server Managers. Helpers and people on single
/// servers are left alone.
pub fn update_access(ctx: &Ctx, owner_emails: Option<Vec<String>>, friend_emails: Option<Vec<String>>, allow_password_login: Option<bool>) -> CmdResult {
    let (owners_n, friends_n) = ctx.app.edit_access(|c| -> Result<_, String> {
        let mut owners = owner_emails.unwrap_or_else(|| c.owner_emails.clone());
        if let Some(mine) = &ctx.who.email {
            if !owners.iter().any(|e| e.eq_ignore_ascii_case(mine)) {
                owners.insert(0, mine.clone());
            }
        }
        let friends = friend_emails.unwrap_or_else(|| c.friend_emails.clone());
        let mut wanted = people::from_email_lists(&owners, &friends);
        let listed: Vec<String> = c.owner_emails.iter().chain(&c.friend_emails).map(|e| e.to_ascii_lowercase()).collect();
        let mut kept = Vec::new();
        for mut p in std::mem::take(&mut c.people) {
            let email = p.email.clone().unwrap_or_default().to_ascii_lowercase();
            if let Some(i) = wanted.iter().position(|w| w.email.as_deref() == Some(email.as_str())) {
                p.grants = wanted.remove(i).grants;
                kept.push(p);
            } else if !listed.contains(&email) {
                kept.push(p);
            }
        }
        kept.extend(wanted);
        c.people = kept;
        people::sync_email_lists(c);
        if let Some(allow_pw) = allow_password_login {
            c.allow_password_login = Some(allow_pw);
        }
        Ok((c.owner_emails.len(), c.friend_emails.len()))
    })?;
    ctx.audit(&format!("updated access list ({owners_n} owners, {friends_n} friends)"));
    Ok(json!({ "ok": true }))
}
