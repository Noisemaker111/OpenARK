//! Privacy-safe, rate-limited blinded pre-join check (`POST /api/friends/check`) for the OpenARK app.
//!
//! Accepts ONLY a 64-hex-char SHA-256 blinded token (`friend_check_token(salt, steam_id)`) where
//! `salt` comes from the server's `ARKWL_s` A2S rule. Neither raw SteamIDs, player names, nor
//! server passwords ever appear in the request, response, or logs.

use crate::auth::client_ip;
use crate::state::{Shared, err};
use ark_contracts::friends::{
    FriendCheckStatus, check_blinded_token, is_valid_check_token, load_locked,
};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use std::time::{Duration, Instant};

const RATE_WINDOW: Duration = Duration::from_secs(600);
const RATE_LIMIT_PER_IP: u32 = 30;

#[derive(Deserialize)]
pub struct CheckReq {
    pub token: String,
}

fn check_rate_limit(app: &Shared, h: &HeaderMap) -> bool {
    let ip = client_ip(h);
    let now = Instant::now();
    let mut map = app.friends_check_limits.lock().unwrap();
    map.retain(|_, (_, first)| now.saturating_duration_since(*first) < RATE_WINDOW);
    let entry = map.entry(ip).or_insert((0, now));
    if now.saturating_duration_since(entry.1) >= RATE_WINDOW {
        *entry = (0, now);
    }
    entry.0 += 1;
    entry.0 <= RATE_LIMIT_PER_IP
}

pub async fn friends_check(
    State(app): State<Shared>,
    h: HeaderMap,
    Json(body): Json<CheckReq>,
) -> Response {
    if !check_rate_limit(&app, &h) {
        return err(StatusCode::TOO_MANY_REQUESTS, "too many checks; try again shortly");
    }
    let token = body.token.trim();
    if !is_valid_check_token(token) {
        return err(StatusCode::BAD_REQUEST, "invalid check token");
    }
    let c = app.cfg();
    let store = load_locked(&c.friends_file());
    let status = check_blinded_token(&store, !c.game.server_password.is_empty(), token);
    let code = match status {
        FriendCheckStatus::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::OK,
    };
    (
        code,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "status": status.as_str() })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use crate::auth::{Role, Session};
    use crate::config::{Config, Game};
    use crate::routes::router;
    use crate::state::App;
    use crate::util;
    use ark_contracts::friends::{FriendsList, friend_check_token};
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, RwLock};
    use tower::ServiceExt;

    fn test_app() -> (Arc<App>, std::path::PathBuf, String, String) {
        let dir = std::env::temp_dir().join(format!(
            "openark-panel-friends-{}-{}",
            std::process::id(),
            util::random_token(6)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("panel.json");
        let c = Config {
            listen: "127.0.0.1:0".into(),
            public_host: "198.51.100.10".into(),
            ark_dir: dir.clone(),
            steamcmd: dir.join("steamcmd.sh"),
            cluster_id: "test-cluster".into(),
            owner_password: "x".into(),
            friend_password: "y".into(),
            owner_emails: vec![],
            friend_emails: vec![],
            people: vec![],
            roles_on: false,
            signups_on: false,
            allow_password_login: Some(true),
            friends_can_use_console: false,
            game: Game::new("SecretJoinPW".into(), "SecretAdminPW".into()),
            maps: vec!["TheIsland".into()],
            custom_maps: vec![],
            mods: vec![],
            hide_vanilla_reusable_engrams: true,
            hide_vanilla_splus_engrams: true,
            auto_engrams: None,
            auto_engrams_include_tek: None,
            admins: vec!["76561198000000001".into()],
            ark_whitelist_enabled: false,
            ark_whitelist: vec![],
            settings: Default::default(),
            map_settings: Default::default(),
            templates: vec![],
            extra_ini: Default::default(),
        };
        c.save(&cfg_path).unwrap();

        let owner_tok = "owner-session-tok".to_string();
        let friend_tok = "friend-session-tok".to_string();
        let mut sessions = HashMap::new();
        sessions.insert(
            owner_tok.clone(),
            Session {
                name: "Owner".into(),
                email: None,
                picture: None,
                role: Role::Owner,
                since: util::now_unix(),
                person: None,
                grants: vec![],
            },
        );
        sessions.insert(
            friend_tok.clone(),
            Session {
                name: "Friend".into(),
                email: None,
                picture: None,
                role: Role::Manager,
                since: util::now_unix(),
                person: None,
                grants: vec![],
            },
        );
        let app = Arc::new(App {
            path: cfg_path,
            token: "cli-bearer-token".into(),
            google: None,
            dev_test_user: false,
            pelican: None,
            cfg: RwLock::new(c),
            sessions: Mutex::new(sessions),
            oauth_states: Mutex::default(),
            failures: Mutex::default(),
            friends_check_limits: Mutex::default(),
            events: tokio::sync::broadcast::channel(16).0,
            live_maps: RwLock::new(vec![json!({
                "map": "TheIsland",
                "title": "The Island",
                "state": "online",
                "players": [{ "name": "LiveFriend", "id": "76561198000000555" }]
            })]),
            poll_nudge: tokio::sync::Notify::new(),
            shutdown: tokio::sync::watch::channel(false).0,
        });
        (app, dir, owner_tok, friend_tok)
    }

    async fn req_json(
        app: &Arc<App>,
        method: &str,
        uri: &str,
        cookie: Option<&str>,
        ip: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(tok) = cookie {
            builder = builder.header(header::COOKIE, format!("ark_session={tok}"));
        }
        if method != "GET" {
            builder = builder.header("x-ark-panel", "1");
        }
        if let Some(ip) = ip {
            builder = builder.header("x-forwarded-for", ip);
        }
        let req = match body {
            Some(v) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(v.to_string()))
                .unwrap(),
            None => builder.body(Body::empty()).unwrap(),
        };
        let res = router(app.clone()).oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    #[tokio::test]
    async fn signed_out_and_friend_cannot_see_or_change_friends_or_password() {
        let (app, dir, owner_tok, friend_tok) = test_app();

        // 1. Signed out -> 401 on every owner & authenticated endpoint.
        for (m, path, body) in [
            ("GET", "/api/friends", None),
            ("POST", "/api/friends/add", Some(json!({ "player": "76561198000000101", "name": "Alice" }))),
            ("POST", "/api/friends/remove", Some(json!({ "steam_id": "76561198000000101" }))),
            ("POST", "/api/friends/allow", Some(json!({ "steam_id": "76561198000000101" }))),
            ("GET", "/api/settings", None),
            ("GET", "/api/status", None),
            ("GET", "/api/hub/whitelist", None),
        ] {
            let (st, _) = req_json(&app, m, path, None, None, body).await;
            assert_eq!(st, StatusCode::UNAUTHORIZED, "{m} {path} must reject signed-out");
        }

        // 2. Signed-in Friend -> 403 on friends/settings, and password redacted in /api/status + /api/hub/whitelist.
        let (st, _) = req_json(&app, "GET", "/api/friends", Some(&friend_tok), None, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, _) = req_json(
            &app,
            "POST",
            "/api/friends/add",
            Some(&friend_tok),
            None,
            Some(json!({ "player": "76561198000000101", "name": "Alice" })),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
        let (st, view) = req_json(&app, "GET", "/api/settings", Some(&friend_tok), None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(!view.to_string().contains("SecretJoinPW") && !view.to_string().contains("SecretAdminPW"), "{view}");

        let (st, status_json) = req_json(&app, "GET", "/api/status", Some(&friend_tok), None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(status_json["join"]["password"], "");
        assert_eq!(status_json["join"]["password_set"], true);

        let (st, wl_json) = req_json(&app, "GET", "/api/hub/whitelist", Some(&friend_tok), None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(wl_json["ark"]["entries"], json!([]));
        assert_eq!(wl_json["ark"]["admins"], json!([]));

        // 3. Owner sees password and manages friends end-to-end.
        let (st, status_owner) = req_json(&app, "GET", "/api/status", Some(&owner_tok), None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(status_owner["join"]["password"], "SecretJoinPW");

        let (st, list0) = req_json(&app, "GET", "/api/friends", Some(&owner_tok), None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(list0["server_password"], "SecretJoinPW");
        assert_eq!(list0["allowed_count"], 0);

        let (st, added) = req_json(
            &app,
            "POST",
            "/api/friends/add",
            Some(&owner_tok),
            None,
            Some(json!({ "player": "76561198000000101", "name": "Alice" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{added}");
        assert_eq!(added["entry"]["name"], "Alice");
        assert_eq!(added["entry"]["status"], "allowed");

        // Blinded pre-check works for Alice (allowed) and Stranger (password_required), rejects raw SteamIDs.
        let loaded = match ark_contracts::friends::load_locked(&app.cfg().friends_file()) {
            ark_contracts::friends::LoadOutcome::Loaded(l) => l,
            other => panic!("expected loaded list, got {other:?}"),
        };
        let alice_tok = friend_check_token(&loaded.salt, 76561198000000101);
        let stranger_tok = friend_check_token(&loaded.salt, 76561198000000999);

        let (st, chk) = req_json(&app, "POST", "/api/friends/check", None, Some("198.51.100.2"), Some(json!({ "token": alice_tok }))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(chk["status"], "allowed");

        let (st, chk) = req_json(&app, "POST", "/api/friends/check", None, Some("198.51.100.2"), Some(json!({ "token": stranger_tok }))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(chk["status"], "password_required");

        let (st, _) = req_json(&app, "POST", "/api/friends/check", None, Some("198.51.100.2"), Some(json!({ "token": "76561198000000101" }))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "raw SteamID must be rejected");

        // Remove Alice -> status flips to removed in both owner API and blinded pre-check.
        let (st, rem) = req_json(
            &app,
            "POST",
            "/api/friends/remove",
            Some(&owner_tok),
            None,
            Some(json!({ "steam_id": "76561198000000101" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(rem["entry"]["status"], "removed");

        let (st, chk) = req_json(&app, "POST", "/api/friends/check", None, Some("198.51.100.2"), Some(json!({ "token": alice_tok }))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(chk["status"], "removed");

        // Allow Alice again -> back to allowed.
        let (st, allow) = req_json(
            &app,
            "POST",
            "/api/friends/allow",
            Some(&owner_tok),
            None,
            Some(json!({ "steam_id": "76561198000000101" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(allow["entry"]["status"], "allowed");

        // Changing server password keeps Alice on the list.
        let mut c2 = app.cfg();
        c2.game.server_password = "RotatedPW99".into();
        app.save(c2).unwrap();
        let (st, chk) = req_json(&app, "POST", "/api/friends/check", None, Some("198.51.100.2"), Some(json!({ "token": alice_tok }))).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(chk["status"], "allowed");

        // Corrupt friends.json -> /api/friends/check returns 503 unavailable and owner sees damaged flag without overwriting.
        std::fs::write(app.cfg().friends_file(), "{corrupt").unwrap();
        let (st, chk) = req_json(&app, "POST", "/api/friends/check", None, Some("198.51.100.3"), Some(json!({ "token": alice_tok }))).await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(chk["status"], "unavailable");
        let (st, list_bad) = req_json(&app, "GET", "/api/friends", Some(&owner_tok), None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(list_bad["damaged"], true);
        assert_eq!(std::fs::read_to_string(app.cfg().friends_file()).unwrap(), "{corrupt");

        // Rate limit triggers after RATE_LIMIT_PER_IP requests from one IP.
        let fresh_list = FriendsList::new();
        std::fs::write(app.cfg().friends_file(), fresh_list.to_json()).unwrap();
        let tok = friend_check_token(&fresh_list.salt, 76561198000000101);
        for _ in 0..super::RATE_LIMIT_PER_IP {
            let (st, _) = req_json(&app, "POST", "/api/friends/check", None, Some("198.51.100.99"), Some(json!({ "token": tok }))).await;
            assert_eq!(st, StatusCode::OK);
        }
        let (st, _) = req_json(&app, "POST", "/api/friends/check", None, Some("198.51.100.99"), Some(json!({ "token": tok }))).await;
        assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
