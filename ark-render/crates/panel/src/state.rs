//! Shared panel runtime state, cluster status poller, SSE event stream, job spawning, and @bob watcher.
use crate::auth::{GoogleOAuth, Role, SESSION_SECS, Session, password_login_allowed, session_token};
use crate::people::{self, Grant, Person};
use crate::bob;
use crate::config::{self, Config};
use crate::pelican;
use crate::server;
use crate::util;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const DEV_TEST_EMAIL: &str = "agent@local.test";

pub struct App {
    pub path: PathBuf,
    /// Lets the `ark` command on the box act as the owner (`/srv/ark/.token`, mode 0600).
    pub token: String,
    pub google: Option<GoogleOAuth>,
    pub dev_test_user: bool,
    pub pelican: Option<pelican::PelicanConfig>,
    pub cfg: RwLock<Config>,
    pub sessions: Mutex<HashMap<String, Session>>,
    pub oauth_states: Mutex<HashMap<String, (String, Instant)>>,
    /// Failed sign-ins per address: (count, first failure). Ten wrong passwords lock out 10 min.
    pub failures: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    /// Rate limiter for blinded `/api/friends/check` requests per client IP.
    pub friends_check_limits: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    pub events: tokio::sync::broadcast::Sender<&'static str>,
    pub live_maps: RwLock<Vec<Value>>,
    pub poll_nudge: tokio::sync::Notify,
    /// Signaled on SIGTERM/Ctrl+C after in-flight jobs finish so open SSE streams close immediately.
    pub shutdown: tokio::sync::watch::Sender<bool>,
}

pub type Shared = Arc<App>;

pub fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

impl App {
    pub fn cfg(&self) -> Config {
        self.cfg.read().unwrap().clone()
    }

    /// Saves a changed config, except who has access: a copy taken before a long job (a mod
    /// download) must not bring back someone removed meanwhile. That list has `edit_access`.
    pub fn save(&self, mut c: Config) -> Result<(), String> {
        let mut live = self.cfg.write().unwrap();
        c.people = live.people.clone();
        c.owner_emails = live.owner_emails.clone();
        c.friend_emails = live.friend_emails.clone();
        c.save(&self.path)?;
        *live = c;
        drop(live);
        self.changed();
        Ok(())
    }

    /// The one way to change `people`: `f` sees the live config, and nothing else writes
    /// between its read and the save. An error from `f` changes nothing.
    pub fn edit_access<T, E: From<String>>(&self, f: impl FnOnce(&mut Config) -> Result<T, E>) -> Result<T, E> {
        let mut live = self.cfg.write().unwrap();
        let mut c = live.clone();
        let out = f(&mut c)?;
        crate::people::sync_email_lists(&mut c);
        c.save(&self.path)?;
        *live = c;
        drop(live);
        self.changed();
        Ok(out)
    }

    fn changed(&self) {
        self.poll_nudge.notify_one();
        let _ = self.events.send("settings");
    }

    pub fn notify(&self, kind: &'static str) {
        self.poll_nudge.notify_one();
        let _ = self.events.send(kind);
    }

    pub fn audit(&self, s: &Session, action: &str) {
        use std::io::Write;
        let who = s.role.name().to_ascii_lowercase();
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.cfg().audit_log()) {
            let _ = writeln!(f, "{}\t{}\t{who}\t{action}", util::stamp(), s.name);
        }
    }

    /// The signed-in person for this ARK cluster request, with their role on it. Someone
    /// who was only given other servers is refused. Changing requests must also carry
    /// `X-Ark-Panel`.
    pub fn session(&self, h: &HeaderMap, changing: bool) -> Result<Session, Response> {
        let mut s = self.signed_in(h, changing)?;
        s.role = people::role_on(&s.grants, people::ARK).ok_or_else(|| err(StatusCode::FORBIDDEN, "you have no access to this server"))?;
        Ok(s)
    }

    /// Anyone signed in and still on the list, whichever servers they were given. What they
    /// may do comes from the live list, so a removal or role change counts on this request.
    pub fn signed_in(&self, h: &HeaderMap, changing: bool) -> Result<Session, Response> {
        let bearer = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        if bearer.is_some_and(|t| !self.token.is_empty() && t == self.token) {
            // `X-Ark-Actor` names the tool in the activity log (`openark server` on the PC).
            let actor: String = h.get("x-ark-actor").and_then(|v| v.to_str().ok()).unwrap_or("").chars().filter(|c| !c.is_control()).take(48).collect();
            let name = if actor.trim().is_empty() { "ark command".to_string() } else { actor.trim().to_string() };
            let grants = vec![Grant { server: None, role: Role::Owner }];
            return Ok(Session { name, email: None, picture: None, role: Role::Owner, since: util::now_unix(), person: None, grants });
        }
        if changing && h.get("x-ark-panel").is_none() {
            return Err(err(StatusCode::FORBIDDEN, "missing X-Ark-Panel header"));
        }
        let token = session_token(h);
        let mut s = match self.sessions.lock().unwrap().get(&token) {
            Some(s) if util::now_unix() < s.since + SESSION_SECS => s.clone(),
            _ if self.dev_test_user => Session {
                name: "Test Agent".to_string(),
                email: Some(DEV_TEST_EMAIL.to_string()),
                picture: None,
                role: Role::Manager,
                since: util::now_unix(),
                person: None,
                grants: Vec::new(),
            },
            _ => return Err(err(StatusCode::UNAUTHORIZED, "sign in first")),
        };
        // The dev copy's stand-in for a signed-in non-owner (`ARK_DEV_TEST_USER`).
        if self.dev_test_user && s.email.as_deref() == Some(DEV_TEST_EMAIL) {
            s.grants = vec![Grant { server: None, role: s.role }];
            return Ok(s);
        }
        let revoked = || err(StatusCode::UNAUTHORIZED, "account access has been revoked");
        let c = self.cfg();
        if s.person.is_some() || s.email.is_some() {
            let person = match (&s.person, &s.email) {
                (Some(id), _) => c.people.iter().find(|p| &p.id == id),
                (None, Some(email)) => Person::by_email(&c, email),
                (None, None) => None,
            }
            .ok_or_else(revoked)?;
            s.person = Some(person.id.clone());
            s.grants = person.grants.clone();
        } else {
            // A shared-password session lasts only while passwords are accepted.
            if !password_login_allowed(self, &c) {
                return Err(revoked());
            }
            s.grants = vec![Grant { server: None, role: s.role }];
        }
        s.role = s.grants.iter().map(|g| g.role).max().ok_or_else(revoked)?;
        Ok(s)
    }

    pub fn edit_sessions(&self, f: impl FnOnce(&mut HashMap<String, Session>)) {
        let mut sessions = self.sessions.lock().unwrap();
        f(&mut sessions);
        let now = util::now_unix();
        sessions.retain(|_, s| now < s.since + SESSION_SECS);
        let path = self.cfg().ark_dir.join("sessions.json");
        let _ = util::write_private(&path, &serde_json::to_string(&*sessions).unwrap_or_default());
    }
}

pub fn load_token(ark_dir: &Path) -> String {
    let path = ark_dir.join(".token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        return t.trim().to_string();
    }
    let t = util::random_token(32);
    let _ = util::write_private(&path, &t);
    t
}

/// Official maps the install can load: a map counts only when its `.umap` file is present.
pub fn installed_maps(c: &Config) -> Vec<&'static str> {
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

pub async fn collect_maps_status(c: &Config) -> Vec<Value> {
    let cluster = c.cluster_maps();
    let mut set = tokio::task::JoinSet::new();
    for (pos, m) in cluster.into_iter().enumerate() {
        let c2 = c.clone();
        set.spawn(async move {
            let unit = c2.unit(&m.map);
            // Enabled = systemd starts it at boot, so a stopped-but_enabled map is one a reboot
            // (or `ark start`) brings back, while stopped-and-not-enabled would stay down.
            let enabled = crate::bootsync::is_enabled(&unit).await;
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
                    "enabled": enabled,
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

pub fn spawn_status_poller(app: Shared) {
    tokio::spawn(async move {
        let mut prev_states = HashMap::new();
        loop {
            let c = app.cfg();
            let maps = collect_maps_status(&c).await;
            // A map that left `online` unasked becomes a server diagnostics report.
            crate::routes::diag_reports::note_map_states(&c, &mut prev_states, &maps);
            *app.live_maps.write().unwrap() = maps;
            let _ = app.events.send("status");
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(4)) => {}
                _ = app.poll_nudge.notified() => {}
            }
        }
    });
}

/// Watches in-game chat (`GetChat` over localhost RCON) on any map with >=1 player online
/// and replies to `@bob <question>` in <0.5 s with live server rates.
pub fn spawn_bob_chat_watcher(app: Shared) {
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

pub async fn events_stream(State(app): State<Shared>, h: HeaderMap) -> Response {
    if let Err(r) = app.signed_in(&h, false) {
        return r;
    }
    let still = app.clone();
    let mut rx = app.events.subscribe();
    let mut shutdown_rx = app.shutdown.subscribe();
    let (tx, mpsc_rx) = tokio::sync::mpsc::channel::<Event>(16);
    tokio::spawn(async move {
        if *shutdown_rx.borrow() {
            return;
        }
        let mut tick = tokio::time::interval(Duration::from_secs(6));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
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
            // Someone removed while their page is open stops hearing from the server.
            if still.signed_in(&h, false).is_err() {
                break;
            }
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

/// Claims and starts a background job; the answer is `{ ok, job }` (follow it with `job wait`).
pub fn start_job<F>(
    app: &Shared,
    s: &Session,
    name: &str,
    map: Option<&str>,
    f: impl FnOnce(Config) -> F + Send + 'static,
) -> Result<Value, crate::api::ApiError>
where
    F: std::future::Future<Output = Result<(), String>> + Send + 'static,
{
    let id = server::begin_job(name, &s.name, map).map_err(|e| crate::api::ApiError::new(StatusCode::CONFLICT, e))?;
    app.audit(s, name);
    app.notify("status");
    let app2 = app.clone();
    let c = app.cfg();
    tokio::spawn(server::JOB_ID.scope(id, async move {
        let r = f(c).await;
        server::end_job(id, &r);
        app2.notify("status");
    }));
    Ok(json!({ "ok": true, "job": id }))
}
