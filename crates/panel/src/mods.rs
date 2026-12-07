//! What the Mods page shows about the server's side of each mod: whether the server has
//! downloaded it and when, which running maps loaded it, and which running maps need a
//! restart to pick up a change (a mod added, removed, reordered, or a newer version on
//! the Workshop than the server's copy).
//!
//! A running map's mods are the `ActiveMods=` list on its server process's command line
//! (`start.sh` is rewritten on every settings save, so it can't say what a map started
//! with). The server's copy of a mod is `Content/Mods/<id>.mod`, which `-automanagedmods`
//! rewrites when it installs or updates.
use crate::config::Config;
use serde_json::{Value, json};
use std::time::UNIX_EPOCH;

fn mtime(p: &std::path::Path) -> Option<u64> {
    std::fs::metadata(p).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

/// The `ActiveMods=` list in a server command line.
pub fn started_with(cmdline: &str) -> Vec<String> {
    cmdline
        .split("?ActiveMods=")
        .nth(1)
        .map(|s| s.split(['?', '\'', ' ', '\0']).next().unwrap_or("").split(',').filter(|s| !s.is_empty()).map(String::from).collect())
        .unwrap_or_default()
}

/// A running map's mods and start time (unix seconds), from its unit's main process.
async fn process(unit: &str) -> (Vec<String>, Option<u64>) {
    let show = crate::server::systemctl(&["show", unit, "-p", "MainPID", "-p", "ExecMainStartTimestamp", "--timestamp=unix"]).await.unwrap_or_default();
    let field = |k: &str| show.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim_start_matches('@').to_string());
    let started = field("ExecMainStartTimestamp=").and_then(|v| v.parse().ok());
    let cmdline = field("MainPID=").and_then(|pid| std::fs::read(format!("/proc/{pid}/cmdline")).ok()).unwrap_or_default();
    (started_with(&String::from_utf8_lossy(&cmdline)), started)
}

pub async fn status(c: &Config) -> Value {
    let running = crate::server::running(c).await;
    let mut ids: Vec<String> = c.mods.clone();
    for list in c.map_mods.values() {
        for id in list {
            if !ids.contains(id) {
                ids.push(id.clone());
            }
        }
    }
    let workshop = crate::workshop_details(ids.clone()).await.unwrap_or_default();
    let updated = |id: &str| workshop.iter().find(|w| w["id"].as_str() == Some(id)).and_then(|w| w["updated"].as_u64());
    let server_copy = |id: &str| mtime(&c.server_dir().join(format!("ShooterGame/Content/Mods/{id}.mod")));

    let mut maps: Vec<Value> = vec![];
    for m in c.cluster_maps() {
        let wanted = c.effective_mods(&m.map);
        let is_running = running.contains(&m.map);
        let (loaded, started) = if is_running { process(&c.unit(&m.map)).await } else { (vec![], None) };
        // A newer Workshop version than the copy this map loaded: the next start updates it.
        let stale: Vec<&String> = loaded.iter().filter(|id| matches!((updated(id), started), (Some(u), Some(s)) if u > s)).collect();
        let reason = if !is_running {
            None
        } else if loaded != wanted {
            Some("its mod list changed".to_string())
        } else if !stale.is_empty() {
            Some(if stale.len() == 1 { "a mod has a newer version on Steam".into() } else { format!("{} mods have newer versions on Steam", stale.len()) })
        } else {
            None
        };
        maps.push(json!({ "map": m.map, "title": m.title, "running": is_running, "started": started, "loaded": loaded, "wanted": wanted, "restart": reason }));
    }

    let mods: Vec<Value> = ids
        .iter()
        .map(|id| {
            let every = c.mods.contains(id);
            let only: Vec<&String> = c.map_mods.iter().filter(|(_, l)| l.contains(id)).map(|(m, _)| m).collect();
            json!({
                "id": id,
                "every_map": every,
                "maps": if every { vec![] } else { only },
                "server_copy": server_copy(id),
                "updated": updated(id),
            })
        })
        .collect();
    json!({ "mods": mods, "maps": maps })
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_the_mods_a_map_started_with() {
        let s = "exec ./ShooterGameServer 'TheIsland?listen?XPMultiplier=3.0?ActiveMods=731604991,1404697612?GameModIds=731604991,1404697612' -server";
        assert_eq!(super::started_with(s), vec!["731604991", "1404697612"]);
        assert!(super::started_with("exec ./ShooterGameServer 'TheIsland?listen' -server").is_empty());
    }
}
