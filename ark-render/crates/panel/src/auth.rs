//! Google OAuth2/PKCE, password login, signed session cookies, and owner/friend role checks.
use crate::api::{ApiError, CmdResult, Ctx};
use crate::config::Config;
use crate::http;
use crate::state::{App, Shared, err};
use crate::util;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::IpAddr;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Role {
    Owner,
    Friend,
}

pub fn role_for_email(c: &Config, email: &str) -> Option<Role> {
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
pub struct Session {
    pub name: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub picture: Option<String>,
    pub role: Role,
    /// Unix seconds; a session lasts 30 days from sign-in, like its cookie.
    pub since: u64,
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

pub fn owner_only(s: &Session) -> Result<(), Response> {
    if s.role == Role::Owner {
        Ok(())
    } else {
        Err(err(StatusCode::FORBIDDEN, "only the owner can do that"))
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

pub async fn auth_info(State(app): State<Shared>) -> Response {
    let c = app.cfg();
    Json(json!({
        "google": app.google.is_some(),
        "password": password_login_allowed(&app, &c),
        "dev_test_user": app.dev_test_user,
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
    let html = format!(
        "<!doctype html><html><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'><title>{title}</title>\
         <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;background:#0b0e12;color:#e6edf3;font:14px/1.5 system-ui,sans-serif;padding:20px}}\
         main{{max-width:440px;background:#12171e;border:1px solid #232d39;border-radius:10px;padding:24px}}\
         h1{{font:600 1.25rem system-ui,sans-serif;margin:0 0 8px}}p{{color:#8b98a8;margin:0 0 18px}}a{{display:inline-block;padding:8px 14px;border-radius:6px;background:#22d3ee;color:#0b0e12;font-weight:600;text-decoration:none}}</style></head>\
         <body><main><h1>{title}</h1><p>{msg}</p><a href='/'>Back to sign in</a></main></body></html>"
    );
    (StatusCode::FORBIDDEN, Html(html)).into_response()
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

    let c = app.cfg();
    let Some(role) = role_for_email(&c, &email) else {
        return auth_error_page(
            "Not on the access list",
            &format!("Signed in as <b>{email}</b>, which isn't approved for this server yet. Ask the server owner to add your Gmail under Access &amp; Whitelist."),
        );
    };

    let token = util::random_token(32);
    let s = Session { name: display_name, email: Some(email.clone()), picture, role, since: util::now_unix() };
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
        Role::Friend
    } else {
        app.failures.lock().unwrap().entry(ip).or_insert((0, Instant::now())).0 += 1;
        return err(StatusCode::UNAUTHORIZED, "wrong password");
    };
    let token = util::random_token(32);
    let s = Session { name, email: None, picture: None, role, since: util::now_unix() };
    app.audit(&s, "signed in");
    app.edit_sessions(|m| {
        m.insert(token.clone(), s);
    });
    let cookie = format!("ark_session={token}; Path=/; HttpOnly; Secure; SameSite=Lax; Max-Age={SESSION_SECS}");
    ([(header::SET_COOKIE, cookie)], Json(json!({ "ok": true }))).into_response()
}

pub async fn logout(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Ok(s) = app.session(&h, true) {
        app.audit(&s, "signed out");
        app.edit_sessions(|m| {
            m.remove(&session_token(&h));
        });
    }
    ([(header::SET_COOKIE, "ark_session=; Path=/; Max-Age=0")], Json(json!({ "ok": true }))).into_response()
}

/// Sets the owner or friend sign-in password (`password` command). Everyone who signed in
/// with the old one signs in again; the session asking stays signed in.
pub fn change_password(ctx: &Ctx, which: &str, pw: &str) -> CmdResult {
    let role = match which {
        "owner" => Role::Owner,
        "friend" => Role::Friend,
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

/// Google sign-in access lists and the password-login switch (`access set`).
pub fn update_access(ctx: &Ctx, owner_emails: Option<Vec<String>>, friend_emails: Option<Vec<String>>, allow_password_login: Option<bool>) -> CmdResult {
    let (app, s) = (&ctx.app, &ctx.who);
    let mut c = app.cfg();
    if let Some(owners) = owner_emails {
        let mut cleaned = clean_emails(owners);
        if let Some(my_email) = &s.email {
            if !cleaned.iter().any(|e| e.eq_ignore_ascii_case(my_email)) {
                cleaned.insert(0, my_email.clone());
            }
        }
        c.owner_emails = cleaned;
    }
    if let Some(friends) = friend_emails {
        c.friend_emails = clean_emails(friends);
    }
    if let Some(allow_pw) = allow_password_login {
        c.allow_password_login = Some(allow_pw);
    }
    let owners_n = c.owner_emails.len();
    let friends_n = c.friend_emails.len();
    app.save(c).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    app.audit(s, &format!("updated access list ({owners_n} owners, {friends_n} friends)"));
    Ok(json!({ "ok": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_for_email_reflects_live_access_list_changes() {
        let mut cfg = crate::config::tests::sample_config();
        cfg.owner_emails = vec!["owner@example.com".into()];
        cfg.friend_emails = vec!["friend@example.com".into()];
        assert_eq!(role_for_email(&cfg, "OWNER@example.com"), Some(Role::Owner));
        assert_eq!(role_for_email(&cfg, "friend@example.com"), Some(Role::Friend));
        cfg.owner_emails.clear();
        cfg.friend_emails.push("owner@example.com".into());
        assert_eq!(role_for_email(&cfg, "owner@example.com"), Some(Role::Friend));
        cfg.friend_emails.retain(|e| e != "friend@example.com");
        assert_eq!(role_for_email(&cfg, "friend@example.com"), None);
    }

    #[test]
    fn dev_test_user_refuses_live_or_oauth_configs() {
        assert!(dev_test_user_allowed("127.0.0.1:8080", "127.0.0.1", false).is_ok());
        assert!(dev_test_user_allowed("localhost:8080", "panel.local", false).is_ok());
        assert!(dev_test_user_allowed("[::1]:8080", "dev.test", false).is_ok());
        assert!(dev_test_user_allowed("127.0.0.1:8080", "127.0.0.1", true).is_err());
        assert!(dev_test_user_allowed("0.0.0.0:8080", "127.0.0.1", false).is_err());
        assert!(dev_test_user_allowed("127.0.0.1:8080", "gameservers.noisemakerjon.com", false).is_err());
        assert!(dev_test_user_allowed("127.0.0.1:8080", "example.com", false).is_err());
    }
}
