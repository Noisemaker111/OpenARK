//! Real-output RCON execution (`rcon-exec`), log-delta capture, and inotify dino-census fallback.
use super::inotify::{wait_dir_file_event, wait_file_modified, wait_until_in_dir};
use super::target::{Target, read_log_delta, resolve_active_log_path, target_child_pid};
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::{DINO_CENSUS_JSON, DINO_CENSUS_REQ, RCON_EXEC_READY, RCON_EXEC_REQ, RCON_EXEC_RES};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn is_no_response(reply: &str) -> bool {
    let t = reply.trim();
    t.is_empty() || t.eq_ignore_ascii_case("Server received, But no response!!")
}

/// Runs an admin command and returns its real output:
/// 1. Direct RCON reply when ARK sends one (`ListPlayers`, `SaveWorld`, `Broadcast`).
/// 2. New lines flushed to the server's `.log` file during the command (via inotify).
/// 3. In-process game-thread exec (`rcon-exec.req` -> `rcon-exec.res`) when loaded.
/// 4. Live dino census fallback (`dino-census.req` -> `dino-census.json`) on cluster maps.
pub fn run_with_output(t: &Target, cmd: &str) -> Result<String, String> {
    let active_log = resolve_active_log_path(&t.log_path, target_child_pid(t));
    let log_pos = std::fs::metadata(&active_log).map(|m| m.len()).unwrap_or(0);
    let rcon_reply = arkrcon::command_at("127.0.0.1", t.rcon_port, &t.admin_password, cmd, Duration::from_secs(30))?;
    if !is_no_response(&rcon_reply) {
        return Ok(rcon_reply);
    }

    if let Some(delta) = read_log_delta(&active_log, log_pos) {
        return Ok(delta);
    }
    if wait_file_modified(&active_log, Duration::from_millis(200)) {
        if let Some(delta) = read_log_delta(&active_log, log_pos) {
            return Ok(delta);
        }
    }

    if t.state_dir.join(RCON_EXEC_READY).exists() {
        if let Ok(out) = run_inproc_exec(&t.state_dir, cmd) {
            if !out.trim().is_empty() {
                return Ok(out);
            }
        }
    }

    if let Some(out) = fallback_from_census(&t.state_dir, cmd) {
        return Ok(out);
    }

    Ok(format!("(command '{cmd}' accepted by RCON with no reply and no server log output)"))
}

fn run_inproc_exec(state_dir: &Path, cmd: &str) -> Result<String, String> {
    let id = format!(
        "{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    );
    let req_path = state_dir.join(RCON_EXEC_REQ);
    let res_path = state_dir.join(RCON_EXEC_RES);
    let payload = serde_json::json!({ "id": id, "cmd": cmd }).to_string();
    atomic_write(&req_path, &payload)?;

    wait_until_in_dir(state_dir, &[RCON_EXEC_RES], Duration::from_secs(10), || {
        let raw = std::fs::read_to_string(&res_path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        if v["id"].as_str() != Some(id.as_str()) {
            return None;
        }
        if let Some(err) = v["error"].as_str() {
            return Some(Err(err.to_string()));
        }
        Some(Ok(v["output"].as_str().unwrap_or("").trim().to_string()))
    })
    .unwrap_or_else(|| Err("in-process exec timed out".into()))
}

fn fallback_from_census(state_dir: &Path, cmd: &str) -> Option<String> {
    let mut parts = cmd.split_whitespace();
    let verb = parts.next()?.to_ascii_lowercase();
    let filter = parts.next().unwrap_or("").to_ascii_lowercase();
    if !matches!(verb.as_str(), "getallstate" | "listdinos" | "getallnumbers" | "getalltamesnumber") {
        return None;
    }
    let census_path = state_dir.join(DINO_CENSUS_JSON);
    if !census_path.exists() {
        return None;
    }
    let _ = std::fs::write(state_dir.join(DINO_CENSUS_REQ), "1\n");
    wait_dir_file_event(state_dir, DINO_CENSUS_JSON, Duration::from_secs(3));

    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&census_path).ok()?).ok()?;
    let wild = v["total_wild"].as_u64().unwrap_or(0);
    let tamed = v["total_tamed"].as_u64().unwrap_or(0);
    let actors = v["total_actors"].as_u64().unwrap_or(0);
    match verb.as_str() {
        "getalltamesnumber" => Some(format!("Found {tamed} tamed dinos.")),
        "getallnumbers" => Some(format!("Wild dinos: {wild}, Tamed dinos: {tamed}, Total actors: {actors}")),
        "listdinos" | "getallstate" => {
            let mut out = Vec::new();
            let species = v["species"].as_array()?;
            for s in species {
                let name = s["species"].as_str().unwrap_or("");
                let cls = s["class_name"].as_str().unwrap_or("");
                if !filter.is_empty() && !name.to_ascii_lowercase().contains(&filter) && !cls.to_ascii_lowercase().contains(&filter) {
                    continue;
                }
                let cnt = s["count"].as_u64().unwrap_or(0);
                let min_l = s["min_level"].as_i64().unwrap_or(0);
                let max_l = s["max_level"].as_i64().unwrap_or(0);
                let avg = s["avg_level"].as_f64().unwrap_or(0.0);
                out.push(format!("{cls} ({name}): {cnt} wild (lvl {min_l}-{max_l}, avg {avg:.1})"));
            }
            if out.is_empty() && !filter.is_empty() {
                if let Some(zones) = v["zones"].as_array() {
                    for z in zones {
                        let zn = z["name"].as_str().unwrap_or("");
                        let ctr = z["container"].as_str().unwrap_or("");
                        if zn.to_ascii_lowercase().contains(&filter)
                            || ctr.to_ascii_lowercase().contains(&filter)
                            || filter.contains("zone")
                        {
                            out.push(format!(
                                "{zn} ({ctr}): cur={}/{} live={} fails={}",
                                z["current"].as_i64().unwrap_or(0),
                                z["desired"].as_i64().unwrap_or(0),
                                z["live_dinos"].as_u64().unwrap_or(0),
                                z["num_spawn_failures"].as_i64().unwrap_or(0)
                            ));
                        }
                    }
                }
            }
            if out.is_empty() {
                Some(format!("0 matches for '{filter}' ({wild} wild, {tamed} tamed, {actors} actors)"))
            } else {
                Some(out.join("\n"))
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_empty_rcon_responses() {
        assert!(is_no_response(""));
        assert!(is_no_response("Server received, But no response!!"));
        assert!(is_no_response("  Server received, But no response!! \n "));
        assert!(!is_no_response("No Players Connected"));
        assert!(!is_no_response("0. Jon, 76561198090749127"));
    }
}
