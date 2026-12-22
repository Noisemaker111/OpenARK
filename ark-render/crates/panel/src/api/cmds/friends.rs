//! Owner-only cluster friends list management (`friends list|add|remove|allow`).
//! Backed by `/srv/ark/friends.json` (`ark_contracts::friends`), shared across all 6 maps.
use super::NoArgs;
use crate::api::{Access, ApiError, Arg, Command, Ctx};
use crate::steam;
use crate::util;
use ark_contracts::friends::{
    FriendEntry, FriendStatus, LoadOutcome, ensure_initialized, is_valid_steam64, load_locked,
    sanitize_name, update_locked,
};
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

fn sort_entries(entries: &mut [FriendEntry]) {
    entries.sort_by(|a, b| {
        let rank = |s: FriendStatus| match s {
            FriendStatus::Allowed => 0u8,
            FriendStatus::Removed => 1u8,
        };
        rank(a.status)
            .cmp(&rank(b.status))
            .then_with(|| b.last_played_at.unwrap_or(0).cmp(&a.last_played_at.unwrap_or(0)))
            .then_with(|| b.added_at.cmp(&a.added_at))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
}

fn entry_json(e: &FriendEntry) -> Value {
    json!({
        "steam_id": e.steam_id.to_string(),
        "name": e.name,
        "status": e.status.as_str(),
        "added_at": e.added_at,
        "added_by": e.added_by,
        "added_map": e.added_map,
        "last_played_at": e.last_played_at,
        "last_map": e.last_map,
        "removed_at": e.removed_at,
        "removed_by": e.removed_by,
    })
}

fn parse_steam_id_arg(raw: &str) -> Result<u64, ApiError> {
    let id = raw
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|&v| is_valid_steam64(v))
        .ok_or_else(|| ApiError::bad("Enter a valid 17-digit SteamID64."))?;
    Ok(id)
}

pub struct FriendsList;
impl Command for FriendsList {
    type Args = NoArgs;
    type Output = Value;
    const NAME: &'static str = "friends list";
    const SUMMARY: &'static str = "list cluster friends (owner only)";
    const ARGS: &'static [Arg] = &[];
    const ACCESS: Access = Access::Owner;
    async fn run(ctx: Ctx, _: NoArgs) -> Result<Value, ApiError> {
        let c = ctx.cfg();
        let path = c.friends_file();
        let (mut entries, damaged_error) = match load_locked(&path) {
            LoadOutcome::Loaded(list) => (list.entries, None),
            LoadOutcome::Missing => match ensure_initialized(&path) {
                Ok(list) => (list.entries, None),
                Err(e) => (Vec::new(), Some(e)),
            },
            LoadOutcome::Unreadable(e) => (Vec::new(), Some(e)),
        };
        sort_entries(&mut entries);

        let live_maps = ctx.app.live_maps.read().unwrap().clone();
        let mut online_players: Vec<Value> = Vec::new();
        for m in &live_maps {
            for p in m["players"].as_array().into_iter().flatten() {
                online_players.push(json!({
                    "name": p["name"],
                    "id": p["id"],
                    "map": m["title"],
                }));
            }
        }

        let allowed_count = entries.iter().filter(|e| e.status == FriendStatus::Allowed).count();
        let removed_count = entries.iter().filter(|e| e.status == FriendStatus::Removed).count();
        Ok(json!({
            "ok": true,
            "entries": entries.iter().map(entry_json).collect::<Vec<_>>(),
            "allowed_count": allowed_count,
            "removed_count": removed_count,
            "damaged": damaged_error.is_some(),
            "damaged_error": damaged_error,
            "server_password_set": !c.game.server_password.is_empty(),
            "server_password": c.game.server_password,
            "online_players": online_players,
        }))
    }
    fn text(out: &Value) -> String {
        let mut lines = Vec::new();
        if let Some(err) = out["damaged_error"].as_str() {
            lines.push(format!("WARNING: friends list is unreadable ({err}); password fallback active."));
        }
        lines.push(format!(
            "{} allowed, {} removed",
            out["allowed_count"].as_u64().unwrap_or(0),
            out["removed_count"].as_u64().unwrap_or(0),
        ));
        for e in out["entries"].as_array().into_iter().flatten() {
            lines.push(format!(
                "  {:<24} {:<18} {}",
                e["name"].as_str().unwrap_or(""),
                e["steam_id"].as_str().unwrap_or(""),
                e["status"].as_str().unwrap_or(""),
            ));
        }
        lines.join("\n")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FriendsAddArgs {
    player: String,
    #[serde(default)]
    name: Option<String>,
}

pub struct FriendsAdd;
impl Command for FriendsAdd {
    type Args = FriendsAddArgs;
    type Output = Value;
    const NAME: &'static str = "friends add";
    const SUMMARY: &'static str = "add a friend ahead of time by SteamID64, profile URL, or vanity name (owner only)";
    const ARGS: &'static [Arg] = &[
        Arg::positional("player", "SteamID64, Steam profile URL, or Steam vanity name"),
        Arg::text("name", "optional display name override"),
    ];
    const ACCESS: Access = Access::Owner;
    async fn run(ctx: Ctx, a: FriendsAddArgs) -> Result<Value, ApiError> {
        let explicit_name = a.name.as_deref().map(sanitize_name).unwrap_or_default();
        let (steam_id, resolved_name) = if let Some(id_str) = steam::extract_steam64(a.player.trim()) {
            let id = parse_steam_id_arg(&id_str)?;
            let name = if !explicit_name.is_empty() {
                explicit_name
            } else {
                steam::resolve_steam_player(&id_str)
                    .await
                    .map(|(_, n)| sanitize_name(&n))
                    .unwrap_or_default()
            };
            (id, name)
        } else {
            let (id_str, steam_name) = steam::resolve_steam_player(a.player.trim())
                .await
                .map_err(ApiError::bad)?;
            let id = parse_steam_id_arg(&id_str)?;
            let name = if !explicit_name.is_empty() {
                explicit_name
            } else {
                sanitize_name(&steam_name)
            };
            (id, name)
        };

        let path = ctx.cfg().friends_file();
        let actor = ctx.who.name.clone();
        let now = util::now_unix();
        let entry = update_locked(&path, |list| {
            let changed = list.upsert_allowed(steam_id, &resolved_name, &actor, None, now, false)?;
            let found = list
                .find(steam_id)
                .cloned()
                .ok_or_else(|| "entry missing after upsert".to_string())?;
            Ok((changed, found))
        })
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        ctx.audit("friends add");
        ctx.app.notify("settings");
        Ok(json!({ "ok": true, "entry": entry_json(&entry) }))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FriendIdArgs {
    steam_id: String,
}

pub struct FriendsRemove;
impl Command for FriendsRemove {
    type Args = FriendIdArgs;
    type Output = Value;
    const NAME: &'static str = "friends remove";
    const SUMMARY: &'static str = "remove a friend so they stay blocked even with a saved password until allowed again (owner only)";
    const ARGS: &'static [Arg] = &[Arg::positional("steam-id", "the friend's 17-digit SteamID64")];
    const ACCESS: Access = Access::Owner;
    async fn run(ctx: Ctx, a: FriendIdArgs) -> Result<Value, ApiError> {
        let steam_id = parse_steam_id_arg(&a.steam_id)?;
        let path = ctx.cfg().friends_file();
        let actor = ctx.who.name.clone();
        let now = util::now_unix();
        let updated = update_locked(&path, |list| {
            if list.find(steam_id).is_none() {
                return Ok((false, None));
            }
            let changed = list.remove_friend(steam_id, &actor, now);
            Ok((changed, list.find(steam_id).cloned()))
        })
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let Some(entry) = updated else {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "friend not found on list"));
        };
        ctx.audit("friends remove");
        ctx.app.notify("settings");
        Ok(json!({ "ok": true, "entry": entry_json(&entry) }))
    }
}

pub struct FriendsAllow;
impl Command for FriendsAllow {
    type Args = FriendIdArgs;
    type Output = Value;
    const NAME: &'static str = "friends allow";
    const SUMMARY: &'static str = "allow a previously removed friend back onto the cluster (owner only)";
    const ARGS: &'static [Arg] = &[Arg::positional("steam-id", "the friend's 17-digit SteamID64")];
    const ACCESS: Access = Access::Owner;
    async fn run(ctx: Ctx, a: FriendIdArgs) -> Result<Value, ApiError> {
        let steam_id = parse_steam_id_arg(&a.steam_id)?;
        let path = ctx.cfg().friends_file();
        let actor = ctx.who.name.clone();
        let now = util::now_unix();
        let updated = update_locked(&path, |list| {
            if list.find(steam_id).is_none() {
                return Ok((false, None));
            }
            let changed = list.allow_again(steam_id, &actor, now);
            Ok((changed, list.find(steam_id).cloned()))
        })
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let Some(entry) = updated else {
            return Err(ApiError::new(StatusCode::NOT_FOUND, "friend not found on list"));
        };
        ctx.audit("friends allow");
        ctx.app.notify("settings");
        Ok(json!({ "ok": true, "entry": entry_json(&entry) }))
    }
}
