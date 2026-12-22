//! Every website address against every kind of caller: an Owner, a Manager, a Helper, an
//! Owner of some other server, someone who has been removed, and a stranger. The requests
//! go through the real router, so a page guessing an address meets the same checks.
use super::*;
use crate::auth::{Role, Session};
use crate::config::Config;
use crate::people::{Grant, Person};
use crate::state::{App, Shared};
use axum::body::Body;
use axum::http::Request;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

/// Who is asking, weakest first after the three that must get nothing.
const STRANGER: &str = "stranger";
const REMOVED: &str = "removed";
const ELSEWHERE: &str = "owner-elsewhere";
const HELPER: &str = "helper";
const MANAGER: &str = "manager";
const OWNER: &str = "owner";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Need {
    Helper,
    Manager,
    Owner,
}

fn person(id: &str, server: Option<&str>, role: Role) -> Person {
    Person {
        id: id.into(),
        name: id.into(),
        email: Some(format!("{id}@example.com")),
        grants: vec![Grant { server: server.map(String::from), role }],
        invite: None,
        added_by: String::new(),
        added_at: 0,
    }
}

fn site(tag: &str) -> Shared {
    let dir = std::env::temp_dir().join(format!("ark-roles-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg: Config = crate::config::tests::sample_config();
    cfg.roles_on = true;
    cfg.ark_dir = dir.clone();
    cfg.allow_password_login = Some(false);
    cfg.game.admin_password = "sekretadmin".into();
    cfg.game.server_password = "sekretjoin".into();
    cfg.people = vec![
        person(OWNER, None, Role::Owner),
        person(MANAGER, Some("ark"), Role::Manager),
        person(HELPER, None, Role::Helper),
        person(ELSEWHERE, Some("abcd1234"), Role::Owner),
    ];
    let sessions: HashMap<String, Session> = [OWNER, MANAGER, HELPER, ELSEWHERE, REMOVED]
        .into_iter()
        .map(|who| {
            let s = Session { name: who.into(), email: Some(format!("{who}@example.com")), picture: None, role: Role::Owner, since: crate::util::now_unix(), person: Some(who.into()), grants: vec![] };
            (who.to_string(), s)
        })
        .collect();
    let path = dir.join("panel.json");
    cfg.save(&path).unwrap();
    Arc::new(App {
        path,
        token: "box-token".into(),
        google: None,
        dev_test_user: false,
        friends_check_limits: Mutex::default(),
        pelican: None,
        cfg: RwLock::new(cfg),
        sessions: Mutex::new(sessions),
        oauth_states: Mutex::default(),
        failures: Mutex::default(),
        events: tokio::sync::broadcast::channel(8).0,
        live_maps: RwLock::new(Vec::new()),
        poll_nudge: tokio::sync::Notify::new(),
        shutdown: tokio::sync::watch::channel(false).0,
    })
}

async fn ask(app: &Shared, who: &str, method: &str, uri: &str, body: &str) -> (u16, String) {
    let mut r = Request::builder().method(method).uri(uri).header("x-ark-panel", "1").header("content-type", "application/json").header("x-forwarded-for", "203.0.113.9");
    if who != STRANGER {
        r = r.header("cookie", format!("ark_session={who}"));
    }
    let res = tower::ServiceExt::oneshot(router(app.clone()), r.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = res.status().as_u16();
    let streaming = res.headers().get("content-type").is_some_and(|t| t.to_str().is_ok_and(|t| t.starts_with("text/event-stream")));
    let bytes = if streaming { Default::default() } else { axum::body::to_bytes(res.into_body(), 4 << 20).await.unwrap() };
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Whether the permission check let the request through (whatever happened after it).
fn let_in(status: u16) -> bool {
    status != 401 && status != 403
}

/// A body no command accepts: an allowed caller stops at "invalid arguments", so nothing
/// on the machine is started, stopped or deleted while the roles are tried.
const PROBE: &str = r#"{"__probe":true}"#;

/// `(method, address, body, least role)` for the ARK cluster. An Owner of another server
/// must get none of these.
fn ark_routes() -> Vec<(&'static str, String, &'static str, Need)> {
    use Need::{Helper, Manager, Owner};
    let mut v: Vec<(&str, String, &str, Need)> = Vec::new();
    for e in crate::api::COMMANDS {
        let need = match e.least_role() {
            Role::Helper => Helper,
            Role::Manager => Manager,
            Role::Owner => Owner,
        };
        v.push(("POST", e.http_path(), PROBE, need));
    }
    for (uri, need) in [
        ("/api/status", Helper),
        ("/api/map/nosuchmap/dinos", Helper),
        ("/api/mods/status", Helper),
        ("/api/settings", Helper),
        ("/api/settings/history", Helper),
        ("/api/backups", Helper),
        ("/api/logs", Helper),
        ("/api/gate", Helper),
        ("/api/client/info", Helper),
        ("/api/client/dll", Helper),
        ("/api/client/pack.zip", Helper),
        ("/api/client/jonspatch.zip", Helper),
        ("/api/analytics", Helper),
        ("/api/live-truth", Helper),
        ("/api/diagnostics", Helper),
        ("/api/telemetry", Helper),
        ("/api/metrics/catalog", Helper),
        ("/api/metrics/compare", Helper),
        ("/api/bob?q=rates", Helper),
    ] {
        v.push(("GET", uri.into(), "", need));
    }
    for what in ["start", "stop", "restart", "save"] {
        v.push(("POST", format!("/api/map/nosuchmap/{what}"), "{}", Manager));
    }
    for what in ["start-all", "stop-all", "restart-running", "update", "backup"] {
        v.push(("POST", format!("/api/cluster/{what}"), "{}", Manager));
    }
    v.push(("POST", "/api/broadcast".into(), r#"{"text":""}"#, Helper));
    v.push(("POST", "/api/console".into(), r#"{"text":"","map":"nosuchmap"}"#, Owner));
    v.push(("POST", "/api/player/kick".into(), r#"{"text":"not-an-id"}"#, Helper));
    for what in ["ban", "unban"] {
        v.push(("POST", format!("/api/player/{what}"), r#"{"text":"not-an-id"}"#, Manager));
    }
    v.push(("POST", "/api/settings/undo".into(), r#"{"__probe":true}"#, Manager));
    v.push(("POST", "/api/settings/propose".into(), r#"{"__probe":true}"#, Manager));
    v.push(("POST", "/api/access".into(), PROBE, Owner));
    v.push(("POST", "/api/templates".into(), PROBE, Manager));
    v.push(("POST", "/api/templates/none/delete".into(), "{}", Owner));
    v.push(("POST", "/api/passwords".into(), r#"{"owner":"short"}"#, Owner));
    v.push(("POST", "/api/backups/..bad/restore".into(), "{}", Owner));
    v.push(("POST", "/api/backups/..bad/delete".into(), "{}", Owner));
    v.push(("PUT", "/api/hub/whitelist/ark".into(), "{}", Owner));
    v.push(("GET", "/api/friends".into(), "", Owner));
    for what in ["add", "remove", "allow"] {
        v.push(("POST", format!("/api/friends/{what}"), PROBE, Owner));
    }
    v
}

/// Routes of another game's server, asked for by someone whose only grant is that server.
fn hub_routes(id: &str) -> Vec<(&'static str, String, &'static str, Need)> {
    use Need::{Helper, Manager, Owner};
    let at = |rest: &str| format!("/api/hub/servers/{id}{rest}");
    vec![
        ("GET", at("/detail"), "", Helper),
        ("GET", at("/whitelist"), "", Helper),
        ("GET", at("/files"), "", Manager),
        ("GET", at("/files/content?file=a"), "", Owner),
        ("GET", at("/websocket"), "", Owner),
        ("POST", at("/power"), r#"{"signal":"restart"}"#, Manager),
        ("POST", at("/command"), r#"{"command":"x"}"#, Owner),
        ("PUT", at("/variable"), r#"{"key":"A","value":"b"}"#, Owner),
        ("POST", at("/files/write"), r#"{"file":"a","content":""}"#, Owner),
        ("POST", at("/backups"), "{}", Manager),
        ("DELETE", at("/backups/u1"), "", Owner),
        ("POST", at("/whitelist"), r#"{"action":"add"}"#, Manager),
    ]
}

fn may(who: &str, need: Need) -> bool {
    match who {
        OWNER => true,
        MANAGER => need != Need::Owner,
        HELPER => need == Need::Helper,
        _ => false,
    }
}

#[tokio::test]
async fn every_role_against_every_ark_action() {
    let app = site("ark");
    let mut wrong = Vec::new();
    for (method, uri, body, need) in ark_routes() {
        for who in [STRANGER, REMOVED, ELSEWHERE, HELPER, MANAGER, OWNER] {
            let (status, answer) = ask(&app, who, method, &uri, body).await;
            if let_in(status) != may(who, need) {
                wrong.push(format!("{who} {method} {uri}: {status} {answer}"));
            }
            assert!(who == OWNER || !(answer.contains("sekretadmin") || answer.contains("sekretjoin")), "{who} {method} {uri} leaks a password: {answer}");
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn every_role_against_another_games_server() {
    let app = site("hub");
    // HELPER holds every server, so the same three roles exist on this one.
    app.cfg.write().unwrap().people[1].grants[0].server = Some("abcd1234".into());
    app.cfg.write().unwrap().people.push(person("ark-only", Some("ark"), Role::Owner));
    let s = app.sessions.lock().unwrap()[OWNER].clone();
    app.sessions.lock().unwrap().insert("ark-only".into(), Session { person: Some("ark-only".into()), email: Some("ark-only@example.com".into()), ..s });
    let mut wrong = Vec::new();
    for (method, uri, body, need) in hub_routes("abcd1234") {
        for who in [STRANGER, REMOVED, "ark-only", HELPER, MANAGER, OWNER] {
            let (status, answer) = ask(&app, who, method, &uri, body).await;
            if let_in(status) != may(who, need) {
                wrong.push(format!("{who} {method} {uri}: {status} {answer}"));
            }
        }
    }
    // Making and unmaking servers is for an Owner of everything, not of one server.
    for (method, uri, body) in [
        ("POST", "/api/hub/servers", r#"{"name":"x","egg_id":1}"#),
        ("DELETE", "/api/hub/servers/7", ""),
        ("GET", "/api/hub/eggs", ""),
        ("GET", "/api/hub/egg-index", ""),
        ("POST", "/api/hub/eggs/import", r#"{"url":"x"}"#),
    ] {
        for who in [STRANGER, REMOVED, ELSEWHERE, "ark-only", HELPER, MANAGER] {
            let (status, _) = ask(&app, who, method, uri, body).await;
            // A body the route can't read is refused before anyone is looked at.
            if let_in(status) && status != 422 {
                wrong.push(format!("{who} {method} {uri}: {status}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Addresses that need no sign-in, each for a stated reason.
const OPEN: &[&str] = &[
    "/", "/access", "/games", "/ark", "/server/{id}", "/assets/app.js", "/assets/app.css", "/art/{name}", "/icons/{file}", "/maps-art/{file}",
    "/auth/google", "/auth/google/callback", "/invite/{token}", "/internal/dynamic-config", "/api/auth/info", "/api/login",
    "/api/logout",
    // The game client downloads map art and updates without a website sign-in.
    "/api/map/{map}/atlas.json", "/api/client/payload/latest", "/api/client/payload/v/{ver}/manifest", "/api/client/payload/v/{ver}/dll",
    "/api/friends/check", "/api/client/status", "/api/client-report", "/api/client-timeline", "ark_contracts::diag_report::INGEST_PATH",
];

/// A new website address fails here until it is given a row in one of the tables above.
#[test]
fn no_address_is_left_out_of_the_matrix() {
    let tried: Vec<String> = ark_routes().into_iter().chain(hub_routes("{id}")).map(|(_, u, _, _)| u.split('?').next().unwrap().to_string()).collect();
    let covered = |route: &str| {
        let parts: Vec<&str> = route.split('/').collect();
        tried.iter().any(|u| {
            let u: Vec<&str> = u.split('/').collect();
            if route.ends_with("{*cmd}") {
                return u.starts_with(&parts[..parts.len() - 1]);
            }
            u.len() == parts.len() && parts.iter().zip(&u).all(|(p, x)| p.starts_with('{') || p == x)
        })
    };
    let elsewhere = ["/api/v1", "/api/events", "/api/workshop", "/api/workshop/search", "/api/me", "/api/rent", "/api/rent/request", "/api/rent/close", "/api/rent/test-signup", "/api/hub/overview", "/api/hub/eggs", "/api/hub/egg-index", "/api/hub/eggs/import", "/api/hub/servers", "/api/hub/servers/{id}", "/api/hub/whitelist"];
    let missing: Vec<&str> = include_str!("mod.rs")
        .lines()
        .filter_map(|l| l.trim().strip_prefix(".route("))
        .map(|r| match r.strip_prefix('"') {
            Some(r) => r.split('"').next().unwrap(),
            None => r.split(',').next().unwrap(),
        })
        .filter(|r| !OPEN.contains(r) && !elsewhere.contains(r) && !covered(r))
        .collect();
    assert!(missing.is_empty(), "add these to the role matrix: {missing:?}");
}

/// The addresses the two matrices don't list one by one.
#[tokio::test]
async fn the_rest_of_the_signed_in_addresses() {
    let app = site("rest");
    for (who, signed_in) in [(STRANGER, false), (REMOVED, false), (ELSEWHERE, true), (HELPER, true)] {
        for uri in ["/api/v1", "/api/events", "/api/hub/overview", "/api/me"] {
            let (status, _) = ask(&app, who, "GET", uri, "").await;
            assert_eq!(let_in(status), signed_in, "{who} {uri}: {status}");
        }
    }
    for who in [STRANGER, REMOVED, ELSEWHERE] {
        for (method, uri, body) in [("POST", "/api/workshop", "[]"), ("GET", "/api/workshop/search?q=a", ""), ("GET", "/api/hub/whitelist", "")] {
            let (status, answer) = ask(&app, who, method, uri, body).await;
            assert!(!let_in(status), "{who} {uri}: {status} {answer}");
        }
    }
}

#[tokio::test]
async fn removing_and_demoting_work_at_once_and_invites_work_once() {
    let app = site("life");
    let (status, _) = ask(&app, MANAGER, "POST", "/api/v1/people/add", r#"{"who":"x","role":"Helper"}"#).await;
    assert_eq!(status, 403);
    let (status, answer) = ask(&app, OWNER, "POST", "/api/v1/people/add", r#"{"who":"Spicy","role":"Helper","servers":["ark"]}"#).await;
    assert_eq!(status, 200, "{answer}");
    let added: serde_json::Value = serde_json::from_str(&answer).unwrap();
    let link = added["invite"].as_str().unwrap().to_string();

    let accept = |link: String| {
        let app = app.clone();
        async move {
            let r = Request::builder().method("POST").uri(link).body(Body::empty()).unwrap();
            let res = tower::ServiceExt::oneshot(router(app), r).await.unwrap();
            let cookie = res.headers().get("set-cookie").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            (res.status().as_u16(), cookie)
        }
    };
    let (status, cookie) = accept(link.clone()).await;
    assert_eq!(status, 303);
    let spicy = cookie.strip_prefix("ark_session=").unwrap().split(';').next().unwrap().to_string();
    assert_eq!(accept(link).await.0, 403, "a link works once");
    assert_eq!(accept("/invite/guessed".into()).await.0, 403);
    assert_eq!(ask(&app, &spicy, "GET", "/api/status", "").await.0, 200);
    assert_eq!(ask(&app, &spicy, "POST", "/api/v1/restart", PROBE).await.0, 403);

    // A change of role counts on the very next request, and so does removal.
    let id = added["id"].as_str().unwrap().to_string();
    let set = format!(r#"{{"id":"{id}","role":"Manager","servers":["ark"]}}"#);
    assert_eq!(ask(&app, OWNER, "POST", "/api/v1/people/set", &set).await.0, 200);
    assert!(let_in(ask(&app, &spicy, "POST", "/api/v1/restart", PROBE).await.0));
    assert_eq!(ask(&app, OWNER, "POST", "/api/v1/people/remove", &format!(r#"{{"id":"{id}"}}"#)).await.0, 200);
    assert_eq!(ask(&app, &spicy, "GET", "/api/status", "").await.0, 401);

    // The list can't be left without an Owner, and every change names who made it.
    let (status, answer) = ask(&app, OWNER, "POST", "/api/v1/people/remove", r#"{"id":"owner"}"#).await;
    assert_eq!(status, 400, "{answer}");
    let log = std::fs::read_to_string(app.cfg().audit_log()).unwrap();
    for line in ["owner\towner\tadded Spicy as Helper of ark", "owner\towner\tremoved Spicy"] {
        assert!(log.contains(line), "{line} missing from\n{log}");
    }
}

#[tokio::test]
async fn a_manager_cannot_make_themselves_an_admin_of_the_world() {
    let app = site("escalate");
    for patch in [
        r#"{"patch":{"admins":["76561198000000000"]}}"#,
        r#"{"patch":{"extra_ini":{"Game.ini":"x"}}}"#,
    ] {
        let (status, answer) = ask(&app, MANAGER, "POST", "/api/v1/settings/put", patch).await;
        assert_eq!(status, 403, "{patch}: {answer}");
    }
    let (_, view) = ask(&app, MANAGER, "GET", "/api/settings", "").await;
    assert!(!view.contains("sekretadmin") && !view.contains("manager@example.com") && !view.contains("owner@example.com"), "{view}");
    let (_, list) = ask(&app, MANAGER, "POST", "/api/v1/people", "{}").await;
    assert!(list.contains("\"name\":\"owner\"") && !list.contains("@example.com"), "{list}");
}

#[test]
fn an_old_two_list_config_becomes_people_without_widening_anyone() {
    let mut c = crate::config::tests::sample_config();
    c.owner_emails = vec!["Jon@Example.com".into()];
    c.friend_emails = vec!["pal@example.com".into()];
    c.people = vec![];
    let back = Config::from_json(&serde_json::to_string(&c).unwrap()).unwrap();
    let roles: Vec<(&str, Role)> = back.people.iter().map(|p| (p.name.as_str(), p.role())).collect();
    assert_eq!(roles, [("jon", Role::Owner), ("pal", Role::Manager)]);
    let again = Config::from_json(&serde_json::to_string(&c).unwrap()).unwrap();
    assert_eq!(again.people[0].id, back.people[0].id, "a restart signs nobody out");

    let mut with_helper = back;
    with_helper.people[1].grants[0].role = Role::Helper;
    crate::people::sync_email_lists(&mut with_helper);
    assert_eq!(with_helper.owner_emails, ["jon@example.com"]);
    assert!(with_helper.friend_emails.is_empty(), "an older panel must not give a Helper a friend's powers");
}

/// A settings save that started before someone was removed must not bring them back.
#[test]
fn a_late_save_does_not_restore_a_removed_person() {
    let app = site("late");
    let stale = app.cfg();
    app.edit_access(|c| -> Result<(), String> {
        c.people.retain(|p| p.id != HELPER);
        Ok(())
    })
    .unwrap();
    app.save(stale).unwrap();
    assert!(app.cfg().people.iter().all(|p| p.id != HELPER));
}

#[test]
fn until_roles_are_on_an_old_list_friend_keeps_what_they_had() {
    let mut c = crate::config::tests::sample_config();
    c.people = crate::people::from_email_lists(&["boss@dev.test".into()], &["pal@dev.test".into()]);
    let who = |email: &str| crate::auth::Session {
        name: "x".into(),
        email: Some(email.into()),
        picture: None,
        role: crate::people::Role::Manager,
        since: 0,
        person: None,
        grants: vec![],
    };
    let run = crate::api::find("run").unwrap();
    c.friends_can_use_console = true;
    c.roles_on = false;
    assert!(run.allowed(&who("pal@dev.test"), &c));
    assert!(!run.allowed(&who("stranger@dev.test"), &c));
    c.roles_on = true;
    assert!(!run.allowed(&who("pal@dev.test"), &c));
}

/// Someone who signed up to ask for a server can do that and nothing else.
#[tokio::test]
async fn a_new_person_can_ask_for_a_server_and_nothing_else() {
    let app = site("rent");
    let want = r#"{"game":"terraria","server_name":"Our world","players":"5–10"}"#;
    let call = |who: &'static str, cookie: String, method: &'static str, uri: &'static str, body: &'static str| {
        let app = app.clone();
        async move {
            let mut r = Request::builder().method(method).uri(uri).header("x-ark-panel", "1").header("content-type", "application/json");
            if !who.is_empty() {
                r = r.header("cookie", format!("ark_session={who}"));
            } else if !cookie.is_empty() {
                r = r.header("cookie", cookie);
            }
            let res = tower::ServiceExt::oneshot(router(app), r.body(Body::from(body)).unwrap()).await.unwrap();
            let status = res.status().as_u16();
            (status, String::from_utf8_lossy(&axum::body::to_bytes(res.into_body(), 4 << 20).await.unwrap()).into_owned())
        }
    };
    let cookie = crate::rent::sign_up(&app, "new@example.com", "New Person").unwrap().split(';').next().unwrap().to_string();

    // Shut until sign-ups are opened.
    assert_eq!(call("", cookie.clone(), "GET", "/api/rent", "").await.0, 404);
    assert_eq!(call("", cookie.clone(), "POST", "/api/rent/request", want).await.0, 404);
    app.cfg.write().unwrap().signups_on = true;
    assert_eq!(call("", String::new(), "GET", "/api/rent", "").await.0, 401);
    assert_eq!(call("", "ark_visitor=guess".into(), "GET", "/api/rent", "").await.0, 401);

    // Nothing else opens to a visitor, under either cookie name.
    let token = cookie.split_once('=').unwrap().1;
    for c in [cookie.clone(), format!("ark_session={token}")] {
        for (method, uri, body, _) in ark_routes().into_iter().chain(hub_routes("abcd1234")) {
            let mut r = Request::builder().method(method).uri(&uri).header("x-ark-panel", "1").header("content-type", "application/json").header("cookie", &c);
            r = r.header("x-forwarded-for", "203.0.113.9");
            let res = tower::ServiceExt::oneshot(router(app.clone()), r.body(Body::from(body)).unwrap()).await.unwrap();
            assert!(!let_in(res.status().as_u16()), "visitor {method} {uri}: {}", res.status());
        }
        for uri in ["/api/me", "/api/v1", "/api/events", "/api/hub/overview"] {
            assert_eq!(call("", c.clone(), "GET", uri, "").await.0, 401, "{uri}");
        }
    }

    let (status, answer) = call("", cookie.clone(), "POST", "/api/rent/request", want).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(call("", cookie.clone(), "POST", "/api/rent/request", want).await.0, 400, "asked twice");
    assert_eq!(call("", cookie.clone(), "POST", "/api/rent/request", r#"{"game":"doom","server_name":"x","players":"1–4"}"#).await.0, 400);
    let (_, seen) = call("", cookie.clone(), "GET", "/api/rent", "").await;
    assert!(seen.contains("Our world") && seen.contains(r#""all":null"#), "{seen}");
    let id = serde_json::from_str::<serde_json::Value>(&seen).unwrap()["mine"][0]["id"].as_str().unwrap().to_string();

    // Only an Owner of everything sees other people's requests or clears them.
    for who in [MANAGER, HELPER, ELSEWHERE] {
        let (_, seen) = call(who, String::new(), "GET", "/api/rent", "").await;
        assert!(!seen.contains("new@example.com"), "{who}: {seen}");
        let close: &'static str = Box::leak(format!(r#"{{"id":"{id}"}}"#).into_boxed_str());
        assert_eq!(call(who, String::new(), "POST", "/api/rent/close", close).await.0, 404, "{who}");
    }
    let (_, seen) = call(OWNER, String::new(), "GET", "/api/rent", "").await;
    assert!(seen.contains("new@example.com"), "{seen}");

    // No dev sign-up on a site with a real address.
    assert_eq!(call("", String::new(), "POST", "/api/rent/test-signup", r#"{"name":"a","email":"a@b.test"}"#).await.0, 404);

    let res = tower::ServiceExt::oneshot(router(app.clone()), Request::builder().method("POST").uri("/api/logout").header("x-ark-panel", "1").header("cookie", &cookie).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(res.status().as_u16(), 200);
    assert_eq!(call("", cookie, "GET", "/api/rent", "").await.0, 401, "signed out");
}
