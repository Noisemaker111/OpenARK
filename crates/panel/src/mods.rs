//! What the Mods page shows about the server's side of each mod: whether the server has
//! downloaded it and when, which running maps loaded it (from `live-mods.json` when live
//! hot-load is active, else the server process's `ActiveMods=`), and which running maps
//! need a handover to pick up a change (a mod removed, reordered, or a newer version on
//! the Workshop than the server's copy).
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

/// What a wanted mod list means for a map that already has `active` loaded.
#[derive(Debug, PartialEq)]
pub enum ModPlan {
    Nothing,
    Add(Vec<u64>),
    NeedsRestart(String),
}

pub fn plan_ids(active: &[String], wanted: &[String]) -> ModPlan {
    if let Some(gone) = active.iter().find(|id| !wanted.contains(id)) {
        return ModPlan::NeedsRestart(format!("mod {gone} would be removed"));
    }
    let kept: Vec<&String> = wanted.iter().filter(|id| active.contains(id)).collect();
    if kept.len() != active.len() || kept.iter().zip(active.iter()).any(|(a, b)| *a != b) {
        return ModPlan::NeedsRestart("loaded mods would change order".into());
    }
    let new: Vec<u64> = wanted.iter().filter(|id| !active.contains(id)).filter_map(|id| id.parse().ok()).collect();
    if new.is_empty() { ModPlan::Nothing } else { ModPlan::Add(new) }
}

/// A running map's mods and start time (unix seconds), from its active server process
/// (checking `child.pid` first when running under `ark supervise`).
async fn process(c: &Config, map: &str) -> (Vec<String>, Option<u64>) {
    let unit = c.unit(map);
    let child_pid_path = c.ark_dir.join("maps").join(map).join("child.pid");
    if let Ok(raw) = std::fs::read_to_string(&child_pid_path) {
        let pid = raw.trim();
        if !pid.is_empty() {
            if let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) {
                let started = mtime(&child_pid_path);
                return (started_with(&String::from_utf8_lossy(&cmdline)), started);
            }
        }
    }
    let show = crate::server::systemctl(&["show", &unit, "-p", "MainPID", "-p", "ExecMainStartTimestamp", "--timestamp=unix"]).await.unwrap_or_default();
    let field = |k: &str| show.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim_start_matches('@').to_string());
    let started = field("ExecMainStartTimestamp=").and_then(|v| v.parse().ok());
    let cmdline = field("MainPID=").and_then(|pid| std::fs::read(format!("/proc/{pid}/cmdline")).ok()).unwrap_or_default();
    (started_with(&String::from_utf8_lossy(&cmdline)), started)
}

/// Reads a running map's `live-mods.json` receipt when written during this boot.
pub fn live_receipt(c: &Config, map: &str, started: Option<u64>) -> Option<Value> {
    let path = c.live_mods_receipt(map);
    let mt = mtime(&path)?;
    if let Some(s) = started {
        if mt + 2 < s {
            return None;
        }
    }
    serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()
}

/// A running map's currently loaded mods (including hot-loaded ones), start time, and live receipt.
pub async fn active_mods(c: &Config, map: &str) -> (Vec<String>, Option<u64>, Option<Value>) {
    let (cmdline_mods, started) = process(c, map).await;
    let receipt = live_receipt(c, map, started);
    let loaded = receipt
        .as_ref()
        .and_then(|r| r.get("mods")?.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect::<Vec<_>>())
        .unwrap_or(cmdline_mods);
    (loaded, started, receipt)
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
        let (loaded, started, live) = if is_running { active_mods(c, &m.map).await } else { (vec![], None, None) };
        let live_phase = live.as_ref().and_then(|r| r.get("phase").and_then(|p| p.as_str())).unwrap_or("");
        let in_progress = matches!(live_phase, "server downloading" | "players downloading" | "mounting");
        // A newer Workshop version than the copy this map loaded: the next handover updates it.
        let stale: Vec<&String> = loaded.iter().filter(|id| matches!((updated(id), started), (Some(u), Some(s)) if u > s)).collect();
        let reason = if !is_running || in_progress {
            None
        } else if loaded != wanted {
            match plan_ids(&loaded, &wanted) {
                ModPlan::NeedsRestart(why) => Some(why),
                ModPlan::Add(_) if live_phase == "failed" => Some("live mod install failed".into()),
                ModPlan::Add(_) if live.is_none() => Some("its mod list changed".into()),
                ModPlan::Add(_) | ModPlan::Nothing => None,
            }
        } else if !stale.is_empty() {
            Some(if stale.len() == 1 { "a mod has a newer version on Steam".into() } else { format!("{} mods have newer versions on Steam", stale.len()) })
        } else {
            None
        };
        maps.push(json!({ "map": m.map, "title": m.title, "running": is_running, "started": started, "loaded": loaded, "wanted": wanted, "restart": reason, "live": live }));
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

    #[test]
    fn plans_live_adds_versus_restarts() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(super::plan_ids(&v(&["1", "2"]), &v(&["1", "2"])), super::ModPlan::Nothing);
        assert_eq!(super::plan_ids(&v(&[]), &v(&["1404697612"])), super::ModPlan::Add(vec![1404697612]));
        assert_eq!(super::plan_ids(&v(&["1", "2"]), &v(&["1", "3", "2"])), super::ModPlan::Add(vec![3]));
        assert!(matches!(super::plan_ids(&v(&["1", "2"]), &v(&["2", "1"])), super::ModPlan::NeedsRestart(_)));
        assert!(matches!(super::plan_ids(&v(&["1", "2"]), &v(&["1"])), super::ModPlan::NeedsRestart(_)));
    }
}
