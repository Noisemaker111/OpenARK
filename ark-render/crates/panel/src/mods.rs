//! What the Mods page shows about the server's side of each mod: whether the server has
//! downloaded it and when, which running maps loaded it (from `live-mods.json` when live
//! hot-load is active, else the server process's `ActiveMods=`), and which running maps
//! need a handover to pick up a change (a mod removed, reordered, or a newer version on
//! the Workshop than the server's copy).
use crate::config::Config;
use serde_json::{Value, json};
use std::path::Path;
use std::time::UNIX_EPOCH;

fn mtime(p: &Path) -> Option<u64> {
    std::fs::metadata(p).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

fn read_ue_fstring(data: &[u8], at: &mut usize) -> Option<String> {
    let hdr = data.get(*at..*at + 4)?;
    let raw_len = i32::from_le_bytes(hdr.try_into().ok()?);
    *at += 4;
    if raw_len == 0 {
        return Some(String::new());
    }
    if raw_len > 0 {
        let n = usize::try_from(raw_len).ok()?;
        let bytes = data.get(*at..*at + n)?;
        *at += n;
        let stripped = bytes.strip_suffix(&[0]).unwrap_or(bytes);
        Some(String::from_utf8_lossy(stripped).into_owned())
    } else {
        let units = usize::try_from(raw_len.checked_neg()?).ok()?;
        let byte_len = units.checked_mul(2)?;
        let bytes = data.get(*at..*at + byte_len)?;
        *at += byte_len;
        let mut u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        if u16s.last() == Some(&0) {
            u16s.pop();
        }
        Some(String::from_utf16_lossy(&u16s))
    }
}

/// Parses key/value string pairs from a binary `modmeta.info` file.
pub fn parse_modmeta_kv(meta: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if meta.len() < 4 {
        return out;
    }
    let count = u32::from_le_bytes([meta[0], meta[1], meta[2], meta[3]]) as usize;
    if count > 1024 {
        return out;
    }
    let mut at = 4usize;
    for _ in 0..count {
        let Some(k) = read_ue_fstring(meta, &mut at) else { break };
        let Some(v) = read_ue_fstring(meta, &mut at) else { break };
        out.push((k, v));
    }
    out
}

/// Returns `true` when `id` is a stackable HUD/buff/QoL/singleton mod that `liblivemods.so` can
/// remove live with 0 s interruption, and `false` for Total Conversion (`ModType=2`) or Map
/// (`ModType=3`) mods that require a map handover/restart.
pub fn is_live_removable_mod(mods_dir: &Path, id: &str) -> bool {
    let meta_path = mods_dir.join(id).join("modmeta.info");
    let Ok(meta) = std::fs::read(&meta_path) else {
        return true;
    };
    for (k, v) in parse_modmeta_kv(&meta) {
        if k.eq_ignore_ascii_case("ModType") && matches!(v.trim(), "2" | "3") {
            return false;
        }
        if (k.eq_ignore_ascii_case("TotalConversion") || k.eq_ignore_ascii_case("MapExtension"))
            && (v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"))
        {
            return false;
        }
    }
    true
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
    Disable(Vec<u64>),
    AddAndDisable { add: Vec<u64>, disable: Vec<u64> },
    NeedsRestart(String),
}

#[allow(dead_code)]
pub fn plan_ids(active: &[String], wanted: &[String]) -> ModPlan {
    plan_ids_with_mods_dir(active, wanted, None)
}

pub fn plan_ids_with_mods_dir(active: &[String], wanted: &[String], mods_dir: Option<&Path>) -> ModPlan {
    let kept_active: Vec<&String> = active.iter().filter(|id| wanted.contains(id)).collect();
    let kept_wanted: Vec<&String> = wanted.iter().filter(|id| active.contains(id)).collect();
    if kept_active != kept_wanted {
        return ModPlan::NeedsRestart("loaded mods would change order".into());
    }
    let removed_raw: Vec<&String> = active.iter().filter(|id| !wanted.contains(id)).collect();
    let mut disable: Vec<u64> = Vec::new();
    for id in removed_raw {
        if let Some(dir) = mods_dir
            && !is_live_removable_mod(dir, id)
        {
            return ModPlan::NeedsRestart(format!("mod {id} is a map/total-conversion mod and needs a restart to remove"));
        }
        let Ok(parsed) = id.parse::<u64>() else {
            return ModPlan::NeedsRestart(format!("mod {id} would be removed"));
        };
        disable.push(parsed);
    }
    let add: Vec<u64> = wanted.iter().filter(|id| !active.contains(id)).filter_map(|id| id.parse().ok()).collect();
    match (add.is_empty(), disable.is_empty()) {
        (true, true) => ModPlan::Nothing,
        (false, true) => ModPlan::Add(add),
        (true, false) => ModPlan::Disable(disable),
        (false, false) => ModPlan::AddAndDisable { add, disable },
    }
}

/// Aggregated live mod update plan across all running cluster maps.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct LiveModUpdatePlan {
    /// Running maps that need new mod(s) mounted live (and written to `live-mods.txt`).
    pub live_mod_maps: Vec<String>,
    /// Unique Workshop mod IDs that must be downloaded (`modinstall::ensure_installed`) and mounted live.
    pub live_mod_ids: Vec<u64>,
    /// Running maps that need mod(s) disabled live (`write_live_mods`).
    pub live_disable_maps: Vec<String>,
    /// Unique Workshop mod IDs being disabled live.
    pub live_disable_ids: Vec<u64>,
    /// Restart reasons for maps that cannot apply the change live.
    pub restart_reasons: Vec<String>,
}

impl LiveModUpdatePlan {
    /// True when `modinstall::ensure_installed` must run for `live_mod_ids` before mounting.
    pub fn needs_download(&self) -> bool {
        !self.live_mod_maps.is_empty() && !self.live_mod_ids.is_empty()
    }

    /// Every running map that needs `live-mods.txt` written (for add, disable, or simultaneous add+disable).
    pub fn maps_needing_live_write(&self) -> Vec<String> {
        let mut out = self.live_mod_maps.clone();
        for m in &self.live_disable_maps {
            if !out.contains(m) {
                out.push(m.clone());
            }
        }
        out
    }
}

/// Plans zero-restart live mod additions, removals, and simultaneous remove+add across running maps.
/// `running_maps` holds `(map_name, currently_active_mod_ids, has_live_receipt)`.
pub fn plan_live_mod_updates(
    running_maps: &[(String, Vec<String>, bool)],
    wanted: &[String],
    mods_dir: Option<&Path>,
) -> LiveModUpdatePlan {
    let mut out = LiveModUpdatePlan::default();
    for (m, active, has_receipt) in running_maps {
        match plan_ids_with_mods_dir(active, wanted, mods_dir) {
            ModPlan::Nothing => {}
            ModPlan::Add(new_ids) => {
                if *has_receipt {
                    out.live_mod_maps.push(m.clone());
                    for id in new_ids {
                        if !out.live_mod_ids.contains(&id) {
                            out.live_mod_ids.push(id);
                        }
                    }
                } else {
                    out.restart_reasons.push(format!("{m}: mods list (needs one handover to enable live mods)"));
                }
            }
            ModPlan::Disable(gone_ids) => {
                if *has_receipt {
                    out.live_disable_maps.push(m.clone());
                    for id in gone_ids {
                        if !out.live_disable_ids.contains(&id) {
                            out.live_disable_ids.push(id);
                        }
                    }
                } else {
                    out.restart_reasons.push(format!("{m}: mod removal (needs one handover to enable live mods)"));
                }
            }
            ModPlan::AddAndDisable { add, disable } => {
                if *has_receipt {
                    out.live_mod_maps.push(m.clone());
                    out.live_disable_maps.push(m.clone());
                    for id in add {
                        if !out.live_mod_ids.contains(&id) {
                            out.live_mod_ids.push(id);
                        }
                    }
                    for id in disable {
                        if !out.live_disable_ids.contains(&id) {
                            out.live_disable_ids.push(id);
                        }
                    }
                } else {
                    out.restart_reasons.push(format!("{m}: mods list (needs one handover to enable live mods)"));
                }
            }
            ModPlan::NeedsRestart(why) => out.restart_reasons.push(format!("{m}: {why}")),
        }
    }
    out
}

/// A running map's mods and start time (unix seconds), from its active server process
/// (checking `child.pid` first when running under `ark supervise`).
async fn process(c: &Config, map: &str) -> (Vec<String>, Option<u64>) {
    let unit = c.unit(map);
    let child_pid_path = c.map_dir(map).join(ark_contracts::paths::CHILD_PID);
    if let Some(pid) = crate::util::read_live_pid(&child_pid_path) {
        if let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) {
            let started = mtime(&child_pid_path);
            return (started_with(&String::from_utf8_lossy(&cmdline)), started);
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
    read_receipt(&c.live_mods_receipt(map), started)
}

/// A `live-mods.json` receipt at `path`, when written since `started` (unix seconds).
pub fn read_receipt(path: &Path, started: Option<u64>) -> Option<Value> {
    let mt = mtime(path)?;
    if let Some(s) = started {
        if mt + 2 < s {
            return None;
        }
    }
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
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
    let ids: Vec<String> = c.mods.clone();
    let workshop = crate::steam::workshop_details(ids.clone()).await.unwrap_or_default();
    let updated = |id: &str| workshop.iter().find(|w| w["id"].as_str() == Some(id)).and_then(|w| w["updated"].as_u64());
    let server_copy = |id: &str| mtime(&c.server_dir().join(format!("ShooterGame/Content/Mods/{id}.mod")));

    let mut maps: Vec<Value> = vec![];
    for m in c.cluster_maps() {
        let wanted = c.mods.clone();
        let is_running = running.contains(&m.map);
        let (loaded, started, live) = if is_running { active_mods(c, &m.map).await } else { (vec![], None, None) };
        let live_phase = live.as_ref().and_then(|r| r.get("phase").and_then(|p| p.as_str())).unwrap_or("");
        let in_progress = matches!(live_phase, "server downloading" | "players downloading" | "mounting" | "disabling");
        // A newer Workshop version than the copy this map loaded: the next handover updates it.
        let stale: Vec<&String> = loaded.iter().filter(|id| matches!((updated(id), started), (Some(u), Some(s)) if u > s)).collect();
        let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
        let reason = if !is_running || in_progress {
            None
        } else if loaded != wanted {
            match plan_ids_with_mods_dir(&loaded, &wanted, Some(&mods_dir)) {
                ModPlan::NeedsRestart(why) => Some(why),
                ModPlan::Add(_) if live_phase == "failed" => Some("live mod install failed".into()),
                ModPlan::Disable(_) if live_phase == "failed" => Some("live mod removal failed".into()),
                ModPlan::AddAndDisable { .. } if live_phase == "failed" => Some("live mod update failed".into()),
                ModPlan::Add(_) | ModPlan::Disable(_) | ModPlan::AddAndDisable { .. } if live.is_none() => {
                    Some("its mod list changed".into())
                }
                ModPlan::Add(_) | ModPlan::Disable(_) | ModPlan::AddAndDisable { .. } | ModPlan::Nothing => None,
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
            json!({
                "id": id,
                "server_copy": server_copy(id),
                "updated": updated(id),
            })
        })
        .collect();
    let always_ours_violations: Vec<Value> = match check_always_ours_ids(&c.mods) {
        Ok(()) => Vec::new(),
        Err(vs) => vs
            .into_iter()
            .map(|r| json!({ "mod_id": r.mod_id.to_string(), "workshop_name": r.workshop_name, "replaced_by": r.openark_feature }))
            .collect(),
    };
    json!({ "mods": mods, "maps": maps, "always_ours_violations": always_ours_violations })
}

/// Checks `mods` against `REPLACED_WORKSHOP_MODS` ("always choose ours over theirs").
pub fn check_always_ours_ids(mods: &[String]) -> Result<(), Vec<&'static ark_contracts::paths::ReplacedWorkshopMod>> {
    let ids: Vec<u64> = mods.iter().filter_map(|s| s.parse::<u64>().ok()).collect();
    let v = ark_contracts::paths::check_always_ours(&ids);
    if v.is_empty() { Ok(()) } else { Err(v) }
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
    fn plans_live_adds_removals_and_restarts() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(super::plan_ids(&v(&["1", "2"]), &v(&["1", "2"])), super::ModPlan::Nothing);
        assert_eq!(super::plan_ids(&v(&[]), &v(&["1404697612"])), super::ModPlan::Add(vec![1404697612]));
        assert_eq!(super::plan_ids(&v(&["1", "2"]), &v(&["1", "3", "2"])), super::ModPlan::Add(vec![3]));
        assert_eq!(super::plan_ids(&v(&["1", "2863707757"]), &v(&["1"])), super::ModPlan::Disable(vec![2863707757]));
        assert_eq!(
            super::plan_ids(&v(&["1", "2"]), &v(&["1", "3"])),
            super::ModPlan::AddAndDisable { add: vec![3], disable: vec![2] }
        );
        assert!(matches!(super::plan_ids(&v(&["1", "2"]), &v(&["2", "1"])), super::ModPlan::NeedsRestart(_)));
    }

    #[test]
    fn classifies_stackable_vs_total_conversion_or_map_mods() {
        fn push_fstr(buf: &mut Vec<u8>, s: &str) {
            buf.extend_from_slice(&(s.len() as i32 + 1).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
        }
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("ark-panel-mods-removable-{ns}"));

        // Stackable HUD mod (ModType=1, e.g. 2863707757 Better Map) -> live removable
        let hud_dir = root.join("2863707757");
        std::fs::create_dir_all(&hud_dir).unwrap();
        let mut meta1 = Vec::new();
        meta1.extend_from_slice(&2u32.to_le_bytes());
        push_fstr(&mut meta1, "ModType");
        push_fstr(&mut meta1, "1");
        push_fstr(&mut meta1, "PrimalGameData");
        push_fstr(&mut meta1, "/Game/Mods/ReworkedMinimap/PrimalGameDataBP_BetterMap");
        std::fs::write(hud_dir.join("modmeta.info"), &meta1).unwrap();
        assert!(super::is_live_removable_mod(&root, "2863707757"));

        // Total Conversion (ModType=2) -> requires restart
        let tc_dir = root.join("9990001");
        std::fs::create_dir_all(&tc_dir).unwrap();
        let mut meta2 = Vec::new();
        meta2.extend_from_slice(&1u32.to_le_bytes());
        push_fstr(&mut meta2, "ModType");
        push_fstr(&mut meta2, "2");
        std::fs::write(tc_dir.join("modmeta.info"), &meta2).unwrap();
        assert!(!super::is_live_removable_mod(&root, "9990001"));

        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            super::plan_ids_with_mods_dir(&v(&["1", "2863707757"]), &v(&["1"]), Some(&root)),
            super::ModPlan::Disable(vec![2863707757])
        );
        assert!(matches!(
            super::plan_ids_with_mods_dir(&v(&["1", "9990001"]), &v(&["1"]), Some(&root)),
            super::ModPlan::NeedsRestart(_)
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn simultaneous_remove_and_add_plans_download_and_live_write_with_zero_restart() {
        // Removing Better Map (2863707757) while simultaneously adding Meat Spoiler (569786012)
        // and Ultra Stacks (761535755) on a running map with live receipt.
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let running = vec![
            ("TheIsland".to_string(), v(&["1404697612", "2863707757"]), true),
            ("Ragnarok".to_string(), v(&["1404697612", "2863707757"]), true),
        ];
        let wanted = v(&["1404697612", "569786012", "761535755"]);
        let plan = super::plan_live_mod_updates(&running, &wanted, None);
        assert!(plan.restart_reasons.is_empty(), "zero restart expected: {:?}", plan.restart_reasons);
        assert!(plan.needs_download(), "added mods must trigger modinstall::ensure_installed");
        assert_eq!(plan.live_mod_ids, vec![569786012, 761535755]);
        assert_eq!(plan.live_disable_ids, vec![2863707757]);
        assert_eq!(plan.live_mod_maps, vec!["TheIsland", "Ragnarok"]);
        assert_eq!(plan.live_disable_maps, vec!["TheIsland", "Ragnarok"]);
        assert_eq!(plan.maps_needing_live_write(), vec!["TheIsland", "Ragnarok"]);
    }

    #[test]
    fn always_ours_flags_replaced_workshop_mods() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let err = super::check_always_ours_ids(&v(&["1404697612", "1428596566", "731604991"])).unwrap_err();
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].mod_id, 1428596566);
        assert!(super::check_always_ours_ids(&v(&["1404697612", "1967741708", "731604991", "3416351002"])).is_ok());
    }
}
