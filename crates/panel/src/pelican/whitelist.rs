//! Per-game whitelist read/write drivers (Minecraft, Valheim, Factorio) with pure parsers.
use super::catalog::play_slug_for_egg;
use super::servers::{server_command, server_detail, server_read_file, server_write_file};
use super::{PelicanConfig, sanitize_id};
use crate::steam;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub struct GameWhitelistAction {
    pub action: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub player: Option<String>,
}

pub fn set_mc_whitelist_property(props: &str, enabled: bool) -> String {
    let mut found = false;
    let mut lines: Vec<String> = props
        .lines()
        .map(|l| {
            if l.trim().starts_with("white-list=") {
                found = true;
                format!("white-list={}", if enabled { "true" } else { "false" })
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        lines.push(format!("white-list={}", if enabled { "true" } else { "false" }));
    }
    format!("{}\n", lines.join("\n"))
}

pub fn parse_valheim_permitted(raw: &str) -> Vec<String> {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .map(String::from)
        .collect()
}

pub async fn server_whitelist_get(cfg: &PelicanConfig, id: &str) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    let detail = server_detail(cfg, safe).await?;
    let egg = detail["egg_name"].as_str().unwrap_or("");
    let slug = play_slug_for_egg(egg);

    match slug.as_str() {
        "mc" => {
            let props = server_read_file(cfg, safe, "/server.properties").await.unwrap_or_default();
            let enabled = props
                .lines()
                .find_map(|l| l.trim().strip_prefix("white-list="))
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
            let wl_raw = server_read_file(cfg, safe, "/whitelist.json").await.unwrap_or_else(|_| "[]".into());
            let parsed: Vec<Value> = serde_json::from_str(&wl_raw).unwrap_or_default();
            let entries: Vec<Value> = parsed
                .into_iter()
                .filter_map(|e| {
                    let name = e["name"].as_str()?.to_string();
                    let uuid = e["uuid"].as_str().unwrap_or("").to_string();
                    Some(json!({ "id": name, "name": name, "meta": uuid }))
                })
                .collect();
            Ok(json!({
                "kind": "minecraft",
                "label": "Minecraft username",
                "placeholder": "Minecraft player username",
                "enabled": enabled,
                "entries": entries,
                "note": "Uses whitelist on/off and whitelist add/remove live on the server.",
            }))
        }
        "valheim" => {
            // Valheim saves permittedlist.txt under .config/unity3d/IronGate/Valheim/permittedlist.txt
            let path = "/.config/unity3d/IronGate/Valheim/permittedlist.txt";
            let raw = server_read_file(cfg, safe, path).await.unwrap_or_default();
            let entries: Vec<Value> = parse_valheim_permitted(&raw)
                .into_iter()
                .map(|id| json!({ "id": id, "name": id }))
                .collect();
            Ok(json!({
                "kind": "valheim",
                "label": "SteamID64 or Steam profile URL",
                "placeholder": "76561198... or steamcommunity.com/id/...",
                "enabled": !entries.is_empty(),
                "entries": entries,
                "note": "Valheim automatically enforces whitelist-only mode whenever permittedlist.txt has at least one SteamID64.",
            }))
        }
        "factorio" => {
            let raw = server_read_file(cfg, safe, "/data/server-whitelist.json")
                .await
                .unwrap_or_else(|_| "[]".into());
            let parsed: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
            let entries: Vec<Value> = parsed.into_iter().map(|n| json!({ "id": n, "name": n })).collect();
            Ok(json!({
                "kind": "factorio",
                "label": "Factorio username",
                "placeholder": "Factorio account username",
                "enabled": !entries.is_empty(),
                "entries": entries,
                "note": "Stored in /data/server-whitelist.json.",
            }))
        }
        _ => Ok(json!({
            "kind": "generic",
            "label": "Player name or Steam ID",
            "placeholder": "Player username or SteamID64",
            "enabled": false,
            "entries": [],
            "note": format!("{egg} uses its server password (under Settings) or in-game console commands for access control."),
        })),
    }
}

pub async fn server_whitelist_action(cfg: &PelicanConfig, id: &str, req: GameWhitelistAction) -> Result<Value, String> {
    let safe = sanitize_id(id)?;
    let detail = server_detail(cfg, safe).await?;
    let egg = detail["egg_name"].as_str().unwrap_or("");
    let slug = play_slug_for_egg(egg);

    match slug.as_str() {
        "mc" => {
            match req.action.as_str() {
                "toggle" => {
                    let on = req.enabled.unwrap_or(false);
                    if let Ok(props) = server_read_file(cfg, safe, "/server.properties").await {
                        let updated = set_mc_whitelist_property(&props, on);
                        server_write_file(cfg, safe, "/server.properties", &updated).await?;
                    }
                    // Best-effort live command if the server is running (offline servers pick up server.properties on boot).
                    let _ = server_command(cfg, safe, if on { "whitelist on" } else { "whitelist off" }).await;
                }
                "add" => {
                    let name = req.player.unwrap_or_default().trim().to_string();
                    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                        return Err("Enter a valid Minecraft username.".into());
                    }
                    server_command(cfg, safe, &format!("whitelist add {name}")).await?;
                }
                "remove" => {
                    let name = req.player.unwrap_or_default().trim().to_string();
                    if name.is_empty() {
                        return Err("Missing username.".into());
                    }
                    server_command(cfg, safe, &format!("whitelist remove {name}")).await?;
                }
                _ => return Err("Unknown whitelist action.".into()),
            }
            server_whitelist_get(cfg, safe).await
        }
        "valheim" => {
            let path = "/.config/unity3d/IronGate/Valheim/permittedlist.txt";
            let raw = server_read_file(cfg, safe, path).await.unwrap_or_default();
            let mut ids = parse_valheim_permitted(&raw);
            match req.action.as_str() {
                "add" => {
                    let (sid, _) = steam::resolve_steam_player(&req.player.unwrap_or_default()).await?;
                    if !ids.contains(&sid) {
                        ids.push(sid);
                    }
                }
                "remove" => {
                    let target = req.player.unwrap_or_default();
                    ids.retain(|x| x != target.trim());
                }
                "toggle" => {
                    if req.enabled == Some(false) {
                        ids.clear();
                    }
                }
                _ => return Err("Unknown whitelist action.".into()),
            }
            let body = format!("// List permitted players ID ONE per line\n{}\n", ids.join("\n"));
            server_write_file(cfg, safe, path, &body).await?;
            server_whitelist_get(cfg, safe).await
        }
        "factorio" => {
            let path = "/data/server-whitelist.json";
            let raw = server_read_file(cfg, safe, path).await.unwrap_or_else(|_| "[]".into());
            let mut names: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
            match req.action.as_str() {
                "add" => {
                    let n = req.player.unwrap_or_default().trim().to_string();
                    if n.is_empty() {
                        return Err("Enter a Factorio username.".into());
                    }
                    if !names.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
                        names.push(n);
                    }
                }
                "remove" => {
                    let target = req.player.unwrap_or_default();
                    names.retain(|x| !x.eq_ignore_ascii_case(target.trim()));
                }
                _ => return Err("Unknown whitelist action.".into()),
            }
            let body = serde_json::to_string_pretty(&names).unwrap_or_else(|_| "[]".into());
            server_write_file(cfg, safe, path, &body).await?;
            server_whitelist_get(cfg, safe).await
        }
        _ => Err("This game does not have an automatic whitelist file; use Settings (server password) or the live Console.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_or_appends_mc_whitelist_property() {
        assert_eq!(set_mc_whitelist_property("motd=Hi\nwhite-list=false\n", true), "motd=Hi\nwhite-list=true\n");
        assert_eq!(set_mc_whitelist_property("motd=Hi\n", true), "motd=Hi\nwhite-list=true\n");
    }

    #[test]
    fn parses_valheim_permitted_list_skipping_comments() {
        let raw = "// header\n 76561198090749127 \n\n// note\n76561198000000001\n";
        assert_eq!(parse_valheim_permitted(raw), vec!["76561198090749127", "76561198000000001"]);
    }
}
