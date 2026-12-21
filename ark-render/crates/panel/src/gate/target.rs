//! Promote targets: the maps one `ark promote` changes, and the running maps outside `--maps` it only reads.
use super::store::{
    LiveChangeEntry, SaveOutcome, append_live_change, map_pid_sync, save_world_and_wait_sync, testmap_pid_sync,
    unit_active_sync,
};
use crate::config::{self, Config};
use crate::testmap;
use crate::util::{now_unix, read_live_pid, stamp};
use ark_contracts::paths::CHILD_PID;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(super) struct PromoteTarget {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) map_dir: PathBuf,
    pub(super) gate_dir: PathBuf,
    pub(super) log_path: PathBuf,
    pub(super) livemods_dst: PathBuf,
    pub(super) arkfix_dst: PathBuf,
    pub(super) tm: Option<testmap::TestMapEntry>,
}

impl PromoteTarget {
    pub(super) fn cluster(c: &Config, map: &str) -> Self {
        Self {
            key: map.to_string(),
            label: map.to_string(),
            map_dir: c.map_dir(map),
            gate_dir: c.gate_dir(),
            log_path: c.server_log(map),
            livemods_dst: c.map_livemods_so(map),
            arkfix_dst: c.map_arkfix_so(map),
            tm: None,
        }
    }

    pub(super) fn testmap(c: &Config, tm: testmap::TestMapEntry) -> Self {
        Self {
            key: tm.map.clone(),
            label: format!("testmap:{}", tm.name),
            map_dir: tm.state_dir.clone(),
            gate_dir: tm.dir.join("gate"),
            log_path: c.server_dir().join("ShooterGame/Saved/Logs").join(&tm.log_file),
            livemods_dst: tm.livemods_so.clone(),
            arkfix_dst: tm.arkfix_so.clone(),
            tm: Some(tm),
        }
    }

    pub(super) fn active(&self, c: &Config) -> bool {
        match &self.tm {
            Some(tm) => testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)),
            None => unit_active_sync(&c.unit(&self.key)),
        }
    }

    pub(super) fn pid(&self, c: &Config) -> Option<u32> {
        let from_file = read_live_pid(&self.map_dir.join(CHILD_PID));
        match &self.tm {
            Some(tm) => from_file.or_else(|| testmap_pid_sync(&tm.unit)),
            None => from_file.or_else(|| map_pid_sync(c, &self.key)),
        }
    }

    pub(super) fn rcon(&self, c: &Config, cmd: &str, timeout: Duration) -> Result<String, String> {
        match &self.tm {
            Some(tm) => arkrcon::command_at("127.0.0.1", tm.rcon_port, &tm.admin_password, cmd, timeout),
            None => {
                let info = c.map_info(&self.key).ok_or_else(|| format!("unknown cluster map '{}'", self.key))?;
                let (_, _, rcon_port) = config::ports(&c.game, info.index);
                arkrcon::command_at("127.0.0.1", rcon_port, &c.game.admin_password, cmd, timeout)
            }
        }
    }

    pub(super) fn players(&self, c: &Config) -> Result<usize, String> {
        self.rcon(c, "ListPlayers", Duration::from_secs(5)).map(|r| arkrcon::parse_players(&r).len())
    }

    pub(super) fn save_if_players(&self, c: &Config) -> Result<SaveOutcome, String> {
        if self.tm.is_none() {
            return save_world_and_wait_sync(c, &self.key);
        }
        let players = self.players(c)?;
        if players == 0 {
            return Ok(SaveOutcome::Empty);
        }
        let t0 = Instant::now();
        if let Some(tm) = &self.tm {
            let wt = crate::wait::target_from_testmap(c, tm);
            match crate::wait::fork_save_sync(&wt.state_dir, &wt.save_paths) {
                Some(Ok(how)) => return Ok(SaveOutcome::Saved { players, ms: t0.elapsed().as_millis() as u64, reply: how }),
                Some(Err(e)) => eprintln!("[save] {}: {e}; saving over RCON", self.label),
                None => {}
            }
        }
        let reply = self
            .rcon(c, "SaveWorld", Duration::from_secs(45))
            .map_err(|e| format!("SaveWorld failed on {} with {players} player(s) online: {e}", self.label))?;
        Ok(SaveOutcome::Saved { players, ms: t0.elapsed().as_millis() as u64, reply: reply.trim().to_string() })
    }

    pub(super) fn record(&self, c: &Config, by: &str, kind: &str, what: &str, hash: &str, result: &str, detail: &str) {
        let entry = LiveChangeEntry {
            ts: stamp(),
            ts_unix: now_unix(),
            who: by.to_string(),
            map: self.label.clone(),
            kind: kind.to_string(),
            what: what.to_string(),
            hash: hash.to_string(),
            result: result.to_string(),
            detail: detail.to_string(),
        };
        append_live_change(&c.ark_dir, &self.gate_dir, &entry);
    }
}


/// The maps a promote changes: one prod-gate testmap, or the running cluster maps in `--maps` (default all).
pub(super) fn promote_targets(c: &Config, maps_spec: Option<&str>, canary: Option<&str>, testmap_name: Option<&str>) -> Result<Vec<PromoteTarget>, String> {
    let targets: Vec<PromoteTarget> = if let Some(name) = testmap_name {
        if maps_spec.is_some() || canary.is_some() {
            return Err("--testmap cannot be combined with --maps or --canary".into());
        }
        let tm = testmap::find(&c.ark_dir, name).ok_or_else(|| format!("no testmap called '{name}'"))?;
        if !tm.prod_gate || !tm.supervised {
            return Err(format!(
                "testmap '{name}' must run with --prod-gate --supervised to stand in for a live map (ark testmap up {name} --from-save <Map> --prod-gate --supervised)"
            ));
        }
        vec![PromoteTarget::testmap(c, tm)]
    } else {
        let names: Vec<String> = match maps_spec {
            None | Some("all") => c.cluster_maps().into_iter().map(|m| m.map).filter(|m| unit_active_sync(&c.unit(m))).collect(),
            Some(list) => {
                let mut v = Vec::new();
                for item in list.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let m = c.resolve_map(item)?.map;
                    if !v.contains(&m) {
                        v.push(m);
                    }
                }
                v
            }
        };
        names.iter().map(|m| PromoteTarget::cluster(c, m)).collect()
    };
    if targets.is_empty() {
        return Err("no running cluster maps matched".into());
    }
    for t in &targets {
        if !t.active(c) {
            return Err(format!("{} is not running", t.label));
        }
    }
    Ok(targets)
}

/// Running cluster maps outside `--maps <list>`: never changed, only read as a proven canary.
pub(super) fn witness_targets(c: &Config, maps_spec: Option<&str>, testmap_name: Option<&str>, targets: &[PromoteTarget]) -> Vec<PromoteTarget> {
    if testmap_name.is_some() || matches!(maps_spec, None | Some("all")) {
        return Vec::new();
    }
    c.cluster_maps()
        .into_iter()
        .map(|m| m.map)
        .filter(|m| !targets.iter().any(|t| t.key == *m) && unit_active_sync(&c.unit(m)))
        .map(|m| PromoteTarget::cluster(c, &m))
        .collect()
}
