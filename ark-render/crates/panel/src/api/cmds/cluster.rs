//! Cluster commands: status, start/stop/restart/save, players, say, run (RCON), player
//! kick/ban, update, backups, logs, jobs. The website's buttons call these same entries.
use super::{NoArgs, map_of};
use crate::api::{Access, ApiError, Arg, Command, Ctx};
use crate::auth::Role;
use crate::config::{self, Config};
use crate::handover;
use crate::server;
use crate::state::{collect_maps_status, start_job};
use crate::wait;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub struct Status;
impl Command for Status {
    type Args = NoArgs;
    type Output = Value;
    const NAME: &'static str = "status";
    const SUMMARY: &'static str = "the cluster at a glance: maps, players, RAM/CPU, join password, running jobs";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[];
    async fn run(ctx: Ctx, _: NoArgs) -> Result<Value, ApiError> {
        let c = ctx.cfg();
        let maps = live_maps(&ctx, &c).await;
        let jobs = server::JOBS.lock().unwrap().clone();
        let s = &ctx.who;
        let owner = s.role == Role::Owner;
        Ok(json!({
            "me": { "name": s.name, "email": s.email, "picture": s.picture, "owner": owner, "console": owner || (c.friends_can_use_console && crate::people::kept_friend(&c, s)), "role": s.role.name(), "manage": s.role.allows(crate::people::Perm::Manage), "own": crate::people::owns_everything(&s.grants), "grants": s.grants, "ark": true },
            "installed": c.server_exe().exists(),
            "maps": maps,
            "join": {
                "password": if owner { c.game.server_password.as_str() } else { "" },
                "password_set": !c.game.server_password.is_empty(),
                "name": c.game.session_name,
                "host": c.public_host,
                "query_port": c.game.query_port
            },
            "jobs": jobs,
        }))
    }
    fn text(s: &Value) -> String {
        let mut out = format!(
            "{}  ·  join password {}\n\n",
            s["join"]["name"].as_str().unwrap_or("ARK"),
            s["join"]["password"].as_str().filter(|x| !x.is_empty()).unwrap_or("(none)")
        );
        for m in s["maps"].as_array().into_iter().flatten() {
            let detail = if m["stats"].is_null() {
                String::new()
            } else {
                let st = &m["stats"];
                let up = st["uptime_s"].as_u64().unwrap_or(0);
                format!(
                    "{} on   {:>4.1} GB   CPU {:>3.0}%   up {}h{:02}m",
                    m["players"].as_array().map(|a| a.len()).unwrap_or(0),
                    st["ram_mb"].as_f64().unwrap_or(0.0) / 1024.0,
                    st["cpu_percent"].as_f64().unwrap_or(0.0),
                    up / 3600,
                    up % 3600 / 60
                )
            };
            out.push_str(&format!("  {:<16} {:<9} {detail}\n", m["title"].as_str().unwrap_or(""), m["state"].as_str().unwrap_or("")));
        }
        // Boot check: a cluster map that is not running after boot must be visible here, and
        // whether it would stay down after the next reboot (not enabled) vs return (enabled).
        let stopped = |want_enabled: bool| -> Vec<String> {
            s["maps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|m| m["state"] == "stopped" && m["enabled"].as_bool().unwrap_or(false) == want_enabled)
                .filter_map(|m| m["map"].as_str().map(String::from))
                .collect()
        };
        let (back_at_boot, stays_down) = (stopped(true), stopped(false));
        if !back_at_boot.is_empty() {
            out.push_str(&format!("\n  NOT RUNNING: {} (enabled: back at next boot; bring up now with `ark start <map>`)\n", back_at_boot.join(", ")));
        }
        if !stays_down.is_empty() {
            out.push_str(&format!("\n  NOT RUNNING AND NOT ENABLED: {} (will NOT return after a reboot; fix: `ark start <map>`, or as root `systemctl enable ark-map@<map>`)\n", stays_down.join(", ")));
        }
        for j in s["jobs"].as_array().into_iter().flatten().filter(|j| j["running"] == true) {
            out.push_str(&format!("\n  working: {} (by {})\n", j["name"].as_str().unwrap_or(""), j["by"].as_str().unwrap_or("")));
        }
        out.trim_end().to_string()
    }
}

async fn live_maps(ctx: &Ctx, c: &Config) -> Vec<Value> {
    let cur = ctx.app.live_maps.read().unwrap().clone();
    if !cur.is_empty() {
        return cur;
    }
    let fresh = collect_maps_status(c).await;
    *ctx.app.live_maps.write().unwrap() = fresh.clone();
    fresh
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapArg {
    map: String,
}

const MAP_OR_ALL: &[Arg] = &[Arg::words("map", "map name (loose: island, gen2, The Island...) or `all`")];

pub struct Start;
impl Command for Start {
    type Args = MapArg;
    type Output = Value;
    const NAME: &'static str = "start";
    const SUMMARY: &'static str = "start a map, or every cluster map with `all`";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = MAP_OR_ALL;
    const JOB: bool = true;
    async fn run(ctx: Ctx, a: MapArg) -> Result<Value, ApiError> {
        if a.map == "all" {
            return start_job(&ctx.app, &ctx.who, "start every map", None, |c| async move {
                for m in c.cluster_maps() {
                    server::start(&c, &m.map).await?;
                }
                Ok(())
            });
        }
        let m = map_of(&ctx.cfg(), &a.map)?;
        let map = m.map.clone();
        start_job(&ctx.app, &ctx.who, &format!("start {}", m.title), Some(&m.map), move |c| async move { server::start(&c, &map).await })
    }
}

pub struct Stop;
impl Command for Stop {
    type Args = MapArg;
    type Output = Value;
    const NAME: &'static str = "stop";
    const SUMMARY: &'static str = "save and stop a map (then back it up), or every running map with `all`";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = MAP_OR_ALL;
    const JOB: bool = true;
    async fn run(ctx: Ctx, a: MapArg) -> Result<Value, ApiError> {
        if a.map == "all" {
            return start_job(&ctx.app, &ctx.who, "stop every map", None, |c| async move {
                for m in server::running(&c).await {
                    server::stop(&c, &m).await?;
                }
                server::backup(&c, "stop-all").await.map(|_| ())
            });
        }
        let m = map_of(&ctx.cfg(), &a.map)?;
        let map = m.map.clone();
        start_job(&ctx.app, &ctx.who, &format!("stop {}", m.title), Some(&m.map), move |c| async move {
            server::stop(&c, &map).await?;
            server::backup(&c, &format!("stop-{map}")).await.map(|_| ())
        })
    }
}

pub struct Restart;
impl Command for Restart {
    type Args = MapArg;
    type Output = Value;
    const NAME: &'static str = "restart";
    const SUMMARY: &'static str = "hand a map over to a fresh server process (players stay), or every running map with `running`/`all`";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = &[Arg::words("map", "map name, or `running` / `all`")];
    const JOB: bool = true;
    async fn run(ctx: Ctx, a: MapArg) -> Result<Value, ApiError> {
        if a.map == "running" || a.map == "all" {
            return start_job(&ctx.app, &ctx.who, "handover the running maps", None, |c| async move {
                for m in &server::running(&c).await {
                    handover::handover_map(&c, m).await?;
                }
                Ok(())
            });
        }
        let m = map_of(&ctx.cfg(), &a.map)?;
        let map = m.map.clone();
        start_job(&ctx.app, &ctx.who, &format!("handover {}", m.title), Some(&m.map), move |c| async move { handover::handover_map(&c, &map).await })
    }
}

pub struct Save;
impl Command for Save {
    type Args = MapArg;
    type Output = Value;
    const NAME: &'static str = "save";
    const SUMMARY: &'static str = "save a map's world now";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = &[Arg::words("map", "map name")];
    async fn run(ctx: Ctx, a: MapArg) -> Result<Value, ApiError> {
        let m = map_of(&ctx.cfg(), &a.map)?;
        ctx.audit(&format!("save {}", m.title));
        let reply = server::rcon(&ctx.cfg(), &m.map, "SaveWorld").await.map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, e))?;
        Ok(json!({ "reply": reply }))
    }
    fn text(out: &Value) -> String {
        out["reply"].as_str().unwrap_or("saved").trim().to_string()
    }
}

pub struct Update;
impl Command for Update {
    type Args = NoArgs;
    type Output = Value;
    const NAME: &'static str = "update";
    const SUMMARY: &'static str = "update the server files (saves, backs up, then hands running maps over)";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = &[];
    const JOB: bool = true;
    async fn run(ctx: Ctx, _: NoArgs) -> Result<Value, ApiError> {
        start_job(&ctx.app, &ctx.who, "update", None, |c| async move {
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
        })
    }
}

pub struct Players;
impl Command for Players {
    type Args = NoArgs;
    type Output = Value;
    const NAME: &'static str = "players";
    const SUMMARY: &'static str = "who is on, per map, with each player's OpenARK client version (owners also see its game folder)";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[];
    async fn run(ctx: Ctx, _: NoArgs) -> Result<Value, ApiError> {
        let c = ctx.cfg();
        let owner = ctx.who.role == Role::Owner;
        let maps = live_maps(&ctx, &c).await;
        let online: Vec<Value> = maps
            .iter()
            .filter(|m| m["state"] == "online")
            .map(|m| {
                let receipt = m["map"].as_str().and_then(|k| crate::util::read_json_file(&c.live_mods_receipt(k)));
                let players = with_clients(m["players"].as_array().map(Vec::as_slice).unwrap_or_default(), receipt.as_ref(), owner);
                json!({ "map": m["map"], "title": m["title"], "players": players })
            })
            .collect();
        Ok(json!({ "maps": online }))
    }
    fn text(out: &Value) -> String {
        let mut s = String::new();
        for m in out["maps"].as_array().into_iter().flatten() {
            let ps = m["players"].as_array().cloned().unwrap_or_default();
            s.push_str(&format!("{} ({})\n", m["title"].as_str().unwrap_or(""), ps.len()));
            for pl in ps {
                let line = format!(
                    "  {:<24} {:<18} {:<12} {}",
                    pl["name"].as_str().unwrap_or(""),
                    pl["id"].as_str().unwrap_or(""),
                    pl["client"].as_str().unwrap_or(""),
                    pl["client_dir"].as_str().unwrap_or("")
                );
                s.push_str(line.trim_end());
                s.push('\n');
            }
        }
        s.trim_end().to_string()
    }
}

pub struct ClientFeed;
impl Command for ClientFeed {
    type Args = NoArgs;
    type Output = Value;
    const NAME: &'static str = "client-feed";
    const SUMMARY: &'static str = "move the client payload feed (what maps want, what old loaders fetch) to the latest OpenARK release now";
    const ARGS: &'static [Arg] = &[];
    async fn run(ctx: Ctx, _: NoArgs) -> Result<Value, ApiError> {
        match crate::client_feed::sync_once(&ctx.cfg()).await {
            Ok(crate::client_feed::Outcome::Current { feed, release }) => Ok(json!({ "published": false, "feed": feed, "release": release })),
            Ok(crate::client_feed::Outcome::Published { from, to }) => Ok(json!({ "published": true, "from": from, "feed": to })),
            Err(e) => Err(ApiError::new(StatusCode::BAD_GATEWAY, e)),
        }
    }
}

/// Each player with its client from the map's `live-mods.json` (livemods `receipt`, matched by
/// name): `client` is `v0.1.14`, `old v18` (pre-v0.1 numbering), `OpenARK, no version`, or
/// `no OpenARK`; `client_dir` (owners only) is the game folder its `hello` named.
fn with_clients(players: &[Value], receipt: Option<&Value>, owner: bool) -> Vec<Value> {
    let known: Vec<Value> = receipt.and_then(|r| r["players"].as_array().cloned()).unwrap_or_default();
    players
        .iter()
        .map(|pl| {
            let mut pl = pl.clone();
            let rec = known.iter().find(|k| k["name"] == pl["name"]);
            let client = match (rec.and_then(|r| r["payload_version"].as_u64()), rec.and_then(|r| r["status"].as_str())) {
                (Some(v), _) if v < 1000 => format!("old v{v}"),
                (Some(v), _) => ark_contracts::release::version_label(v),
                (None, Some("no DLL")) => "no OpenARK".into(),
                (None, Some(_)) => "OpenARK, no version".into(),
                (None, None) => String::new(),
            };
            pl["client"] = json!(client);
            if owner && let Some(d) = rec.and_then(|r| r["client_dir"].as_str()) {
                pl["client_dir"] = json!(d);
            }
            pl
        })
        .collect()
}

#[cfg(test)]
mod client_tests {
    use super::*;

    #[test]
    fn players_show_each_client_version_and_owners_see_the_folder() {
        let players = vec![json!({"name": "Jon", "id": "1"}), json!({"name": "Sismeel", "id": "2"}), json!({"name": "Vanilla", "id": "3"})];
        let receipt = json!({"players": [
            {"name": "Jon", "status": "ready", "payload_version": 1014, "client_dir": "D:/OpenARK Tiny/ShooterGame/Binaries/Win64"},
            {"name": "Sismeel", "status": "ready", "payload_version": 18},
            {"name": "Vanilla", "status": "no DLL"}
        ]});
        let out = with_clients(&players, Some(&receipt), true);
        assert_eq!(out[0]["client"], "v0.1.14");
        assert_eq!(out[0]["client_dir"], "D:/OpenARK Tiny/ShooterGame/Binaries/Win64");
        assert_eq!(out[1]["client"], "old v18");
        assert_eq!(out[2]["client"], "no OpenARK");
        let friend = with_clients(&players, Some(&receipt), false);
        assert!(friend[0].get("client_dir").is_none(), "only owners see folders");
        assert_eq!(with_clients(&players, None, true)[0]["client"], "");
        let text = Players::text(&json!({"maps": [{"title": "The Island", "players": out}]}));
        assert!(text.contains("Sismeel") && text.contains("old v18"), "{text}");
    }
}

/// Runs `cmd` with its real output on one map (or every running map) through RCON.
async fn on_maps(c: &Config, map: Option<&str>, cmd: &str) -> Result<Vec<Value>, ApiError> {
    let targets: Vec<String> = match map {
        Some(m) => vec![map_of(c, m)?.map],
        None => server::running(c).await,
    };
    if targets.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_GATEWAY, "no map is running"));
    }
    let mut out = vec![];
    for m in targets {
        let r = match wait::target_from_cluster_map(c, &m) {
            Ok(target) => {
                let cmd_owned = cmd.to_string();
                tokio::task::spawn_blocking(move || wait::run_with_output(&target, &cmd_owned)).await.map_err(|e| e.to_string()).and_then(|res| res)
            }
            Err(e) => Err(e),
        };
        let title = c.map_info(&m).map(|i| i.title).unwrap_or(m);
        out.push(json!({ "map": title, "reply": r.unwrap_or_else(|e| format!("({e})")) }));
    }
    Ok(out)
}

fn replies_text(out: &Value) -> String {
    let lines: Vec<String> = out["replies"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|x| format!("[{}] {}", x["map"].as_str().unwrap_or(""), x["reply"].as_str().unwrap_or("").trim_end()))
        .collect();
    lines.join("\n")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SayArgs {
    message: String,
}

pub struct Say;
impl Command for Say {
    type Args = SayArgs;
    type Output = Value;
    const NAME: &'static str = "say";
    const SUMMARY: &'static str = "message everyone on every running map";
    const ACCESS: Access = Access::Moderate;
    const ARGS: &'static [Arg] = &[Arg::words("message", "the message")];
    async fn run(ctx: Ctx, a: SayArgs) -> Result<Value, ApiError> {
        let msg = a.message.trim().replace(['\r', '\n'], " ");
        ctx.audit(&format!("broadcast: {msg}"));
        let replies = on_maps(&ctx.cfg(), None, &format!("Broadcast {msg} ({})", ctx.who.name)).await?;
        Ok(json!({ "replies": replies }))
    }
    fn text(_: &Value) -> String {
        "sent".into()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunArgs {
    map: String,
    command: String,
}

pub struct Run;
impl Command for Run {
    type Args = RunArgs;
    type Output = Value;
    const NAME: &'static str = "run";
    const SUMMARY: &'static str = "admin command (RCON) with its real output on a map, testmap or `all` running maps";
    const ARGS: &'static [Arg] = &[Arg::positional("map", "map, testmap name or `all`"), Arg::words("command", "the admin command")];
    async fn run(ctx: Ctx, a: RunArgs) -> Result<Value, ApiError> {
        let c = ctx.cfg();
        let cmd = a.command.trim().replace(['\r', '\n'], " ");
        ctx.audit(&format!("console ({}): {cmd}", a.map));
        if let Some(tm) = crate::testmap::find(&c.ark_dir, &a.map) {
            let target = wait::target_from_testmap(&c, &tm);
            let title = target.title.clone();
            let reply = tokio::task::spawn_blocking(move || wait::run_with_output(&target, &cmd)).await.map_err(|e| e.to_string())??;
            return Ok(json!({ "replies": [{ "map": title, "reply": reply }] }));
        }
        let map = (a.map != "all").then_some(a.map.as_str());
        Ok(json!({ "replies": on_maps(&c, map, &cmd).await? }))
    }
    fn text(out: &Value) -> String {
        replies_text(out)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayerArgs {
    steam_id: String,
    #[serde(default)]
    map: Option<String>,
}

const PLAYER_ARGS: &[Arg] = &[Arg::positional("steam-id", "the player's Steam id"), Arg::text("map", "kick on this map only (default: every running map)")];

async fn player_action(ctx: Ctx, a: PlayerArgs, what: &str, rcon: &str) -> Result<Value, ApiError> {
    if !config::valid_mod_id(&a.steam_id) {
        return Err(ApiError::bad("not a Steam id"));
    }
    ctx.audit(&format!("{what} {} on {}", a.steam_id, a.map.as_deref().unwrap_or("every running map")));
    let map = if what == "kick" { a.map.as_deref() } else { None };
    Ok(json!({ "replies": on_maps(&ctx.cfg(), map, &format!("{rcon} {}", a.steam_id)).await? }))
}

pub struct Kick;
impl Command for Kick {
    type Args = PlayerArgs;
    type Output = Value;
    const NAME: &'static str = "player kick";
    const SUMMARY: &'static str = "kick a player by Steam id";
    const ACCESS: Access = Access::Moderate;
    const ARGS: &'static [Arg] = PLAYER_ARGS;
    async fn run(ctx: Ctx, a: PlayerArgs) -> Result<Value, ApiError> {
        player_action(ctx, a, "kick", "KickPlayer").await
    }
    fn text(out: &Value) -> String {
        replies_text(out)
    }
}

pub struct Ban;
impl Command for Ban {
    type Args = PlayerArgs;
    type Output = Value;
    const NAME: &'static str = "player ban";
    const SUMMARY: &'static str = "ban a player by Steam id on every running map";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = PLAYER_ARGS;
    async fn run(ctx: Ctx, a: PlayerArgs) -> Result<Value, ApiError> {
        player_action(ctx, a, "ban", "BanPlayer").await
    }
    fn text(out: &Value) -> String {
        replies_text(out)
    }
}

pub struct Unban;
impl Command for Unban {
    type Args = PlayerArgs;
    type Output = Value;
    const NAME: &'static str = "player unban";
    const SUMMARY: &'static str = "unban a player by Steam id on every running map";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = PLAYER_ARGS;
    async fn run(ctx: Ctx, a: PlayerArgs) -> Result<Value, ApiError> {
        player_action(ctx, a, "unban", "UnbanPlayer").await
    }
    fn text(out: &Value) -> String {
        replies_text(out)
    }
}

pub struct Backups;
impl Command for Backups {
    type Args = NoArgs;
    type Output = Value;
    const NAME: &'static str = "backups";
    const SUMMARY: &'static str = "list world backups";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[];
    async fn run(ctx: Ctx, _: NoArgs) -> Result<Value, ApiError> {
        Ok(json!({ "backups": server::list_backups(&ctx.cfg()) }))
    }
    fn text(out: &Value) -> String {
        let lines: Vec<String> = out["backups"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| format!("  {:<48} {:>6.0} MB", x["name"].as_str().unwrap_or(""), x["size_mb"].as_f64().unwrap_or(0.0)))
            .collect();
        lines.join("\n")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupArgs {
    #[serde(default)]
    reason: Option<String>,
}

pub struct Backup;
impl Command for Backup {
    type Args = BackupArgs;
    type Output = Value;
    const NAME: &'static str = "backup";
    const SUMMARY: &'static str = "save every running map and back up every world now";
    const ACCESS: Access = Access::Manage;
    const ARGS: &'static [Arg] = &[Arg::optional("reason", "backup reason in the file name (default manual, e.g. offsite)")];
    const JOB: bool = true;
    async fn run(ctx: Ctx, a: BackupArgs) -> Result<Value, ApiError> {
        let reason = a.reason.unwrap_or_else(|| "manual".into());
        if reason.is_empty() || !reason.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')) {
            return Err(ApiError::bad("backup reason may only contain letters, numbers, '-', '_' and '.'"));
        }
        start_job(&ctx.app, &ctx.who, "backup", None, |c| async move {
            for m in server::running(&c).await {
                let _ = server::rcon(&c, &m, "SaveWorld").await;
            }
            server::backup(&c, &reason).await.map(|_| ())
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupName {
    name: String,
}

const BACKUP_NAME: &[Arg] = &[Arg::positional("name", "backup file name (see `ark backups`)")];

fn checked_backup(name: &str) -> Result<(), ApiError> {
    if server::valid_backup_name(name) { Ok(()) } else { Err(ApiError::bad("no such backup")) }
}

pub struct BackupRestore;
impl Command for BackupRestore {
    type Args = BackupName;
    type Output = Value;
    const NAME: &'static str = "backup restore";
    const SUMMARY: &'static str = "restore the worlds a cluster backup holds, leaving the rest (stops the maps)";
    const ARGS: &'static [Arg] = BACKUP_NAME;
    const JOB: bool = true;
    async fn run(ctx: Ctx, a: BackupName) -> Result<Value, ApiError> {
        checked_backup(&a.name)?;
        let name = a.name.clone();
        start_job(&ctx.app, &ctx.who, &format!("restore {}", a.name), None, move |c| async move { server::restore(&c, &name).await })
    }
}

pub struct BackupDelete;
impl Command for BackupDelete {
    type Args = BackupName;
    type Output = Value;
    const NAME: &'static str = "backup delete";
    const SUMMARY: &'static str = "delete a backup file";
    const ARGS: &'static [Arg] = BACKUP_NAME;
    async fn run(ctx: Ctx, a: BackupName) -> Result<Value, ApiError> {
        checked_backup(&a.name)?;
        ctx.audit(&format!("delete backup {}", a.name));
        std::fs::remove_file(ctx.cfg().backups_dir().join(&a.name)).map_err(|e| ApiError::new(StatusCode::NOT_FOUND, e.to_string()))?;
        Ok(json!({ "ok": true }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogsArgs {
    #[serde(default)]
    map: Option<String>,
    #[serde(default)]
    lines: Option<u64>,
}

pub struct Logs;
impl Command for Logs {
    type Args = LogsArgs;
    type Output = Value;
    const NAME: &'static str = "logs";
    const SUMMARY: &'static str = "recent server log lines (one map/testmap, or every running map + activity + live changes)";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[Arg::optional("map", "map or testmap name"), Arg::number("lines", "lines per log (default 60)")];
    async fn run(ctx: Ctx, a: LogsArgs) -> Result<Value, ApiError> {
        let c = ctx.cfg();
        let n = a.lines.unwrap_or(60).clamp(1, 5000) as usize;
        if let Some(name) = a.map {
            let (title, path) = map_log(&c, &name)?;
            return Ok(json!({ "map": title, "lines": server::tail(&path, n) }));
        }
        let mut server_logs = vec![];
        for m in server::running(&c).await {
            let title = c.map_info(&m).map(|i| i.title).unwrap_or_else(|| m.clone());
            server_logs.push(json!({ "map": title, "lines": server::tail(&c.server_log(&m), n) }));
        }
        Ok(json!({
            "server": server_logs,
            "activity": server::tail(&c.audit_log(), 100),
            "live_changes": crate::gate::read_live_changes(&c.gate_dir(), 100),
        }))
    }
    fn text(out: &Value) -> String {
        match out["lines"].as_array() {
            Some(lines) => lines.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
            None => crate::api::render_text(out),
        }
    }
}

/// The active log file of a cluster map or testmap.
pub fn map_log(c: &Config, name: &str) -> Result<(String, std::path::PathBuf), String> {
    let base = if let Some(tm) = crate::testmap::find(&c.ark_dir, name) {
        (tm.name.clone(), c.server_dir().join("ShooterGame/Saved/Logs").join(&tm.log_file))
    } else {
        let m = c.resolve_map(name)?;
        (m.title, c.server_log(&m.map))
    };
    Ok(base)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobArgs {
    id: String,
    #[serde(default)]
    since: Option<u64>,
    #[serde(default)]
    timeout_s: Option<u64>,
}

pub struct JobWait;
impl Command for JobWait {
    type Args = JobArgs;
    type Output = Value;
    const NAME: &'static str = "job wait";
    const SUMMARY: &'static str = "wait (up to --timeout-s, default 50 s) for a job to end; returns its log from line --since";
    const ACCESS: Access = Access::View;
    const ARGS: &'static [Arg] = &[
        Arg::positional("id", "job id a job command returned"),
        Arg::number("since", "first log line to return (lines already shown)"),
        Arg::number("timeout-s", "longest wait in seconds (default 50, max 300)"),
    ];
    async fn run(_: Ctx, a: JobArgs) -> Result<Value, ApiError> {
        let id: u64 = a.id.parse().map_err(|_| ApiError::bad(format!("bad job id {}", a.id)))?;
        let since = a.since.unwrap_or(0) as usize;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(a.timeout_s.unwrap_or(50).min(300));
        loop {
            let done = server::JOB_DONE.notified();
            tokio::pin!(done);
            done.as_mut().enable();
            let Some(job) = server::JOBS.lock().unwrap().iter().find(|j| j.id == id).cloned() else {
                return Err(ApiError::new(StatusCode::NOT_FOUND, format!("job {id} is gone (website restarted?); check the map with `ark status`")));
            };
            // Answer when the job ends, at the deadline, or (when following) with new log lines.
            let new_lines = a.since.is_some() && job.log.len() > since;
            if !job.running || new_lines || tokio::time::Instant::now() >= deadline {
                let from = since.min(job.log.len());
                return Ok(json!({
                    "id": job.id, "name": job.name, "by": job.by, "map": job.map,
                    "running": job.running, "ok": job.ok,
                    "log": job.log[from..], "shown": job.log.len(),
                }));
            }
            // A job end wakes this at once; log lines are picked up within 2 s.
            let _ = tokio::time::timeout(Duration::from_secs(2).min(deadline - tokio::time::Instant::now()), done).await;
        }
    }
}
