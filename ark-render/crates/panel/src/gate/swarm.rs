//! arkswarm in the staging gate: finding the binary, holding its bots connected across a change,
//! and reading its verdict. Split from stage.rs, which decides when the swarm runs.
use crate::testmap;
use crate::util::{now_unix, read_json_file};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub fn find_arkswarm_bin(ark_dir: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ARK_SWARM_BIN") {
        let pb = PathBuf::from(p.trim());
        if pb.is_file() {
            return Some(pb);
        }
    }
    // The arkswarm built with this `ark` (`vps live` copies both into one folder) speaks the
    // same flags as this gate; an older /srv/ark/bin/arkswarm may not.
    if let Some(sib) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("arkswarm")))
        && sib.is_file()
    {
        return Some(sib);
    }
    for rel in [
        "bin/arkswarm",
        "release-target/release/arkswarm",
        "cargo-target/release/arkswarm",
    ] {
        let cand = ark_dir.join(rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("arkswarm");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwarmCheckSummary {
    pub sustained_in_world: u32,
    pub handshake_p50_ms: f64,
    pub ack_rtt_p50_ms: f64,
    pub replication_bunches: u64,
    pub peak_open_actor_channels: u32,
}

/// Validates an `arkswarm run --out <json>` report for real UDP handshake + actor replication health.
pub fn validate_arkswarm_report(report: &Value, expected_bots: u32) -> Result<SwarmCheckSummary, String> {
    let stats = report.get("stats").ok_or("arkswarm report missing 'stats'")?;
    let sustained = stats["sustained_in_world"].as_u64().unwrap_or(0) as u32;
    let failed = stats["failed_bots"].as_u64().unwrap_or(0) as u32;
    let closed_early = stats["closed_early_bots"].as_u64().unwrap_or(0) as u32;
    let repl_bunches = stats["total_replication_bunches"].as_u64().unwrap_or(0);
    let peak_ch = stats["peak_open_actor_channels"].as_u64().unwrap_or(0) as u32;
    let hs_p50 = stats["handshake_in_world_ms"]["p50"].as_f64().unwrap_or(0.0);
    let rtt_p50 = stats["ack_rtt_ms"]["p50"].as_f64().unwrap_or(0.0);

    if failed > 0 || closed_early > 0 || sustained < expected_bots {
        let reasons = stats["failure_reasons"]
            .as_object()
            .map(|m| {
                m.iter()
                    .map(|(k, v)| format!("{k} ({}x)", v.as_u64().unwrap_or(1)))
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .unwrap_or_default();
        // Bots own no DLC: a DLC map's copy (Extinction, Aberration, Genesis) refuses them at login.
        let hint = if reasons.contains("own this DLC") {
            "; arkswarm bots own no DLC, so stage libraries on a free map's copy (--stage-map TheIsland or Ragnarok)"
        } else {
            ""
        };
        return Err(format!(
            "arkswarm staging failed: sustained={sustained}/{expected_bots} failed={failed} closed_early={closed_early}{}{hint}",
            if reasons.is_empty() { String::new() } else { format!(" [{reasons}]") }
        ));
    }
    if repl_bunches == 0 || peak_ch == 0 {
        return Err(format!(
            "arkswarm staging failed: bots reached InWorld but observed no actor replication (bunches={repl_bunches}, peak_actor_channels={peak_ch})"
        ));
    }
    Ok(SwarmCheckSummary {
        sustained_in_world: sustained,
        handshake_p50_ms: hs_p50,
        ack_rtt_p50_ms: rtt_p50,
        replication_bunches: repl_bunches,
        peak_open_actor_channels: peak_ch,
    })
}

/// How long the swarm may take to get every bot InWorld before the gate gives up. A staging
/// copy that sat empty has its memory paged out (arkfix ram/cold), so the first join refaults.
const SWARM_JOIN_TIMEOUT: Duration = Duration::from_secs(45);

/// arkswarm bots held connected across the whole check: they join first (`wait_in_world`),
/// stay through the swap and soak, and leave when `finish` signals them. A fixed `--duration`
/// counted bots still mid-handshake when it ran out as neither InWorld nor failed
/// (sustained=0/2 failed=0 on Dec 13 2026, a 2 s hold that started before the hot-swaps).
pub(super) struct SwarmSession {
    child: Option<Child>,
    out_path: PathBuf,
    ready_path: PathBuf,
    expected_bots: u32,
}

impl SwarmSession {
    pub(super) fn start(bin: &Path, tm: &testmap::TestMapEntry, map: &str, bots: u32) -> Result<Self, String> {
        let stem = format!("arkswarm-stage-{}-{}", std::process::id(), now_unix());
        let out_path = tm.dir.join(format!("{stem}.json"));
        let ready_path = tm.dir.join(format!("{stem}.ready"));
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(&ready_path);
        let addr = format!("127.0.0.1:{}", tm.game_port);
        let mut cmd = Command::new(bin);
        cmd.args([
            "run",
            "--addr",
            &addr,
            "--bots",
            &bots.to_string(),
            "--ramp-ms",
            "15",
            "--duration",
            "0",
            "--map",
            map,
            "--handshake-timeout",
            &SWARM_JOIN_TIMEOUT.as_secs().to_string(),
            "--quiet",
            "--ready-file",
        ])
        .arg(&ready_path)
        .arg("--out")
        .arg(&out_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        if !tm.server_password.is_empty() {
            cmd.args(["--password", &tm.server_password]);
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn arkswarm ({}): {e}", bin.display()))?;
        Ok(Self {
            child: Some(child),
            out_path,
            ready_path,
            expected_bots: bots,
        })
    }

    /// Blocks until every bot is InWorld (arkswarm's ready file), so the change is made with
    /// the swarm already connected. On exit or timeout the swarm's own report says why.
    pub(super) fn wait_in_world(&mut self) -> Result<u64, String> {
        let t0 = Instant::now();
        loop {
            if self.ready_path.is_file() {
                let _ = std::fs::remove_file(&self.ready_path);
                return Ok(t0.elapsed().as_millis() as u64);
            }
            let exited = self.child.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(Some(_))));
            if exited || t0.elapsed() >= SWARM_JOIN_TIMEOUT {
                let why = match self.stop_and_report() {
                    Ok(s) => format!("{}/{} bots InWorld", s.sustained_in_world, self.expected_bots),
                    Err(e) => e,
                };
                return Err(format!(
                    "arkswarm bots did not all reach InWorld {} ({why}); nothing was changed",
                    if exited { "before arkswarm exited".to_string() } else { format!("within {} s", SWARM_JOIN_TIMEOUT.as_secs()) }
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    pub(super) fn finish(mut self) -> Result<SwarmCheckSummary, String> {
        self.stop_and_report()
    }

    /// Disconnects the swarm and returns its whole report (per-bot gaps included), unjudged.
    pub(super) fn finish_raw(mut self) -> Result<Value, String> {
        self.stop_raw()
    }

    /// Signals the swarm to disconnect (SIGTERM), waits for it, and validates its report.
    fn stop_and_report(&mut self) -> Result<SwarmCheckSummary, String> {
        let report = self.stop_raw()?;
        validate_arkswarm_report(&report, self.expected_bots)
    }

    fn stop_raw(&mut self) -> Result<Value, String> {
        let child = self.child.take().ok_or("arkswarm child already consumed")?;
        #[cfg(unix)]
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
        #[cfg(not(unix))]
        let mut child = child;
        #[cfg(not(unix))]
        let _ = child.kill();
        let output = child
            .wait_with_output()
            .map_err(|e| format!("waiting for arkswarm: {e}"))?;
        let report = read_json_file(&self.out_path);
        let _ = std::fs::remove_file(&self.out_path);
        let _ = std::fs::remove_file(&self.ready_path);
        if !output.status.success() && report.is_none() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "arkswarm exited with {}: {}",
                output.status,
                stderr.trim()
            ));
        }
        report.ok_or_else(|| {
            format!(
                "arkswarm exited cleanly but did not write report {}",
                self.out_path.display()
            )
        })
    }
}

impl Drop for SwarmSession {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        let _ = std::fs::remove_file(&self.out_path);
        let _ = std::fs::remove_file(&self.ready_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arkswarm_report_validation_checks_in_world_and_actor_replication() {
        let ok = serde_json::json!({
            "stats": {
                "target_bots": 2,
                "connected_in_world": 2,
                "sustained_in_world": 2,
                "failed_bots": 0,
                "closed_early_bots": 0,
                "total_replication_bunches": 148,
                "peak_open_actor_channels": 24,
                "handshake_in_world_ms": { "p50": 42.5 },
                "ack_rtt_ms": { "p50": 1.15 },
                "failure_reasons": {}
            }
        });
        let s = validate_arkswarm_report(&ok, 2).unwrap();
        assert_eq!(s.sustained_in_world, 2);
        assert_eq!(s.replication_bunches, 148);
        assert_eq!(s.peak_open_actor_channels, 24);

        let no_repl = serde_json::json!({
            "stats": {
                "sustained_in_world": 2,
                "failed_bots": 0,
                "closed_early_bots": 0,
                "total_replication_bunches": 0,
                "peak_open_actor_channels": 0,
                "failure_reasons": {}
            }
        });
        assert!(validate_arkswarm_report(&no_repl, 2).unwrap_err().contains("replication"));

        let dropped = serde_json::json!({
            "stats": {
                "sustained_in_world": 1,
                "failed_bots": 1,
                "closed_early_bots": 0,
                "total_replication_bunches": 50,
                "peak_open_actor_channels": 10,
                "failure_reasons": { "handshake timeout": 1 }
            }
        });
        let err = validate_arkswarm_report(&dropped, 2).unwrap_err();
        assert!(err.contains("handshake timeout"), "{err}");
        assert!(!err.contains("own no DLC"), "{err}");

        // Dec 13 2026: Extinction's staging copy refused both bots at login.
        let dlc = serde_json::json!({
            "stats": {
                "sustained_in_world": 0,
                "failed_bots": 2,
                "closed_early_bots": 0,
                "failure_reasons": { "NMT_Failure: You don't own this DLC.": 2 }
            }
        });
        let err = validate_arkswarm_report(&dlc, 2).unwrap_err();
        assert!(err.contains("--stage-map TheIsland"), "{err}");
    }
}
