//! Boot survival: the set of systemd-enabled `ark-map@*` units matches the panel's cluster
//! maps, so every live map comes back after a reboot (and a removed map does not). Enable and
//! disable only touch boot links, never a running unit. deploy/cpu-priority.sh installs the
//! polkit rule (start/stop/restart) and the sudoers rule (enable/disable, own units only)
//! that let the `ark` user do this without a password.
use crate::config::Config;
use crate::server::systemctl;
use std::process::Stdio;
use tokio::process::Command;

/// Whether systemd starts the unit at boot (`systemctl is-enabled` == "enabled").
pub async fn is_enabled(unit: &str) -> bool {
    systemctl(&["is-enabled", unit]).await.is_ok_and(|s| s.trim() == "enabled")
}

/// The enabled `ark-map@*` instances systemd knows, as bare map names.
pub async fn enabled_map_units() -> Vec<String> {
    let Ok(out) = systemctl(&["list-unit-files", "ark-map@*", "--state=enabled", "--plain", "--no-legend"]).await else {
        return vec![];
    };
    out.lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter_map(|u| u.strip_prefix("ark-map@"))
        .map(|m| m.strip_suffix(".service").unwrap_or(m).to_string())
        .collect()
}

/// What a boot-time enable sync should change: enable every cluster map not yet enabled,
/// disable every enabled instance the cluster no longer lists.
pub fn boot_enable_plan(cluster: &[String], enabled_now: &[String]) -> (Vec<String>, Vec<String>) {
    let enable = cluster.iter().filter(|m| !enabled_now.iter().any(|e| e == *m)).cloned().collect();
    let disable = enabled_now.iter().filter(|m| !cluster.iter().any(|c| c == *m)).cloned().collect();
    (enable, disable)
}

/// Runs `systemctl enable|disable` for one of ark's own units. Enable/disable cannot be
/// narrowed by polkit (systemd passes no unit detail for that action, Dec 2026 measurement),
/// so deploy/cpu-priority.sh grants them through a sudoers rule scoped to exactly these
/// units; the plain call is tried first (it works wherever the rule is already in place).
pub async fn set_unit_enabled(unit: &str, enabled: bool) -> Result<String, String> {
    let verb = if enabled { "enable" } else { "disable" };
    match systemctl(&[verb, unit]).await {
        Ok(out) => Ok(out),
        Err(_) => run_sudo_set_enabled(verb, unit).await,
    }
}

async fn run_sudo_set_enabled(verb: &str, unit: &str) -> Result<String, String> {
    let out = Command::new("sudo")
        .args(["-n", "systemctl", verb, unit])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() {
        Ok(text)
    } else {
        Err(format!("{} {}", text, String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Makes the enabled set match the panel's map list. Best-effort: a failure is logged, not
/// fatal — `ark status` flags a live map that is not enabled, and cpu-priority apply repairs it.
pub async fn sync_enabled_maps(c: &Config) {
    let cluster: Vec<String> = c.cluster_maps().iter().map(|m| m.map.clone()).collect();
    let (enable, disable) = boot_enable_plan(&cluster, &enabled_map_units().await);
    for m in &enable {
        match set_unit_enabled(&c.unit(m), true).await {
            Ok(_) => println!("boot survival: enabled {} (returns after reboot)", c.unit(m)),
            Err(e) => println!("boot survival: could not enable {}: {e}", c.unit(m)),
        }
    }
    for m in &disable {
        match set_unit_enabled(&c.unit(m), false).await {
            Ok(_) => println!("boot survival: disabled {} (not a cluster map)", c.unit(m)),
            Err(e) => println!("boot survival: could not disable {}: {e}", c.unit(m)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boot_enable_plan_enables_missing_cluster_maps_and_disables_removed_ones() {
        let cluster = vec!["TheIsland".to_string(), "Gen2".to_string()];
        let enabled = vec!["Gen2".to_string(), "Ragnarok".to_string()];
        let (enable, disable) = boot_enable_plan(&cluster, &enabled);
        assert_eq!(enable, ["TheIsland"]);
        assert_eq!(disable, ["Ragnarok"]);
        // Already in sync: nothing to change.
        let (enable, disable) = boot_enable_plan(&cluster, &cluster);
        assert!(enable.is_empty() && disable.is_empty());
        // Nothing enabled (fresh box / static template fixed): enable the whole cluster.
        let (enable, _) = boot_enable_plan(&cluster, &[]);
        assert_eq!(enable, cluster);
    }
}
