//! `servers`: the cluster plus recent/favorite servers from Steam, queried live (A2S_INFO) in parallel.

use super::{Arg, Command, Ctx};
use crate::launcher::{self, Server};
use crate::patcher::inspect_status;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ServersArgs {
    /// Skip the live A2S query (offline list only).
    pub no_query: bool,
}

#[derive(Serialize)]
pub struct ServerRow {
    pub name: String,
    pub map: String,
    /// `host:query_port`: what `join` accepts.
    pub target: String,
    pub address: String,
    pub query_port: u16,
    pub cluster: bool,
    pub last_played: u64,
    pub online: Option<bool>,
    pub players: Option<u8>,
    pub max_players: Option<u8>,
    pub ping_ms: Option<u64>,
    pub locked: Option<bool>,
}

/// Recent servers first (GUI order), then the cluster maps not already listed.
pub fn choices(ctx: &Ctx) -> Vec<Server> {
    let st = inspect_status(&ctx.cfg, ctx.game);
    let mut rows = launcher::recent(st.game_dir.as_deref(), st.steam_root.as_deref());
    for s in launcher::cluster() {
        if !rows.iter().any(|r| r.key() == s.key()) {
            rows.push(s);
        }
    }
    rows
}

pub fn target_of(s: &Server) -> String {
    let host = s.address.rsplit_once(':').map_or(s.address.as_str(), |(h, _)| h);
    format!("{host}:{}", s.query)
}

/// What `game join` sends the payload: the game address and the query port. The game
/// connects to the game port only (the listed `address`); `host:0` when only the query port
/// is known, so the payload reads the game port from A2S_INFO. Sending `host:query_port` as
/// the game address connected to 27015 and timed out at 65 s (2026-12-13).
pub fn join_target(s: &Server) -> (String, u16) {
    let (host, port) = s.address.rsplit_once(':').map_or((s.address.as_str(), 0), |(h, p)| (h, p.parse::<u16>().unwrap_or(0)));
    (format!("{host}:{port}"), s.query)
}

/// Resolve `join`'s target: a map or server name, `Name - Map`, a listed address, or any
/// `host:query_port` (the payload finds the game port from A2S).
pub fn resolve(ctx: &Ctx, raw: &str) -> Result<Server, String> {
    let want = raw.trim();
    let list = choices(ctx);
    let found = list.iter().find(|s| {
        let named = format!("{} - {}", s.name, s.map);
        [s.map.as_str(), named.as_str(), s.address.as_str(), target_of(s).as_str()]
            .iter()
            .any(|c| !c.is_empty() && c.eq_ignore_ascii_case(want))
            || s.address.split_once(':').is_some_and(|(h, p)| p != "0" && format!("{h}:{p}").eq_ignore_ascii_case(want))
    });
    if let Some(s) = found {
        return Ok(s.clone());
    }
    let (host, port) = want
        .rsplit_once(':')
        .ok_or_else(|| format!("Unknown server '{want}'. Use a map name from `OpenARK.exe servers` or host:query_port."))?;
    let port: u16 = port.parse().map_err(|_| format!("Bad port in '{want}'."))?;
    let host_ok = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    if !host_ok || port == 0 {
        return Err(format!("Bad server address '{want}'."));
    }
    Ok(Server {
        name: want.to_string(),
        address: format!("{host}:0"),
        query: port,
        map: String::new(),
        last_played: 0,
    })
}

pub struct Servers;
impl Command for Servers {
    type Args = ServersArgs;
    type Output = Vec<ServerRow>;
    const NAME: &'static str = "servers";
    const SUMMARY: &'static str = "Cluster and recent servers with live player count and ping";
    const ARGS: &'static [Arg] = &[Arg::flag("no-query", "List only; skip the live player/ping query")];
    fn run(ctx: &Ctx, args: ServersArgs) -> Result<Vec<ServerRow>, String> {
        let list = choices(ctx);
        let infos: Vec<_> = if args.no_query {
            list.iter().map(|_| None).collect()
        } else {
            std::thread::scope(|s| {
                let handles: Vec<_> = list.iter().map(|srv| s.spawn(move || crate::server_info::query_info(srv))).collect();
                handles.into_iter().map(|h| h.join().ok().flatten()).collect()
            })
        };
        Ok(list
            .iter()
            .zip(infos)
            .map(|(s, info)| ServerRow {
                name: s.name.clone(),
                map: info.as_ref().map(|i| i.map.clone()).filter(|m| !m.is_empty()).unwrap_or_else(|| s.map.clone()),
                target: target_of(s),
                address: s.address.clone(),
                query_port: s.query,
                cluster: s.is_cluster(),
                last_played: s.last_played,
                online: (!args.no_query).then_some(info.is_some()),
                players: info.as_ref().map(|i| i.players),
                max_players: info.as_ref().map(|i| i.max),
                ping_ms: info.as_ref().map(|i| i.ping as u64),
                locked: info.as_ref().map(|i| i.locked),
            })
            .collect())
    }
    fn text(v: &serde_json::Value) -> String {
        let mut out = Vec::new();
        for r in v.as_array().into_iter().flatten() {
            let live = match r["online"].as_bool() {
                Some(true) => format!(
                    "{}/{} players, {} ms{}",
                    r["players"], r["max_players"], r["ping_ms"],
                    if r["locked"] == true { ", password" } else { "" }
                ),
                Some(false) => "offline".into(),
                None => "-".into(),
            };
            out.push(format!(
                "{:<22} {:<16} {:<38} {}{}",
                r["target"].as_str().unwrap_or(""),
                r["map"].as_str().unwrap_or(""),
                r["name"].as_str().unwrap_or(""),
                live,
                if r["cluster"] == true { "" } else { "  (recent)" }
            ));
        }
        out.join("\n")
    }
}
