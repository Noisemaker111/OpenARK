//! `ark gate`: CLI and JSON summary of active passes, blocks, live hashes, alerts, and rollbacks; `ark gate handover` (seamless handover with players on).
use super::store::{
    BlockRecord, PassRecord, default_actor, parse_block_record, parse_pass_record,
    read_live_changes, record_live_change, unblock_artifact,
};
use crate::config::Config;
use crate::util::read_json_file;
use ark_contracts::paths::{GATE_REFUSAL_JSON, blocked_dir, passes_dir};
use ark_contracts::sha256::short_hash;
use serde_json::{Value, json};

pub fn cmd_gate(c: &Config, args: &[&str]) -> Result<(), String> {
    let gdir = c.gate_dir();
    match args {
        [] | ["status"] => {
            let v = gate_status_json(c);
            let passes = v["passes"].as_array().map(|a| a.len()).unwrap_or(0);
            let blocked = v["blocked"].as_array().cloned().unwrap_or_default();
            println!("Safety gate: {}", gdir.display());
            println!("  Staging passes: {passes}");
            println!("  Blocked hashes: {}", blocked.len());
            for b in &blocked {
                println!(
                    "    BLOCKED {} ({}, {}): {}",
                    short_hash(b["hash"].as_str().unwrap_or("")),
                    b["kind"].as_str().unwrap_or(""),
                    b["map"].as_str().unwrap_or(""),
                    b["reason"].as_str().unwrap_or("")
                );
            }
            if let Some(wr) = v["web_release"].as_object() {
                let cur = wr.get("current").and_then(|x| x["sha"].as_str()).unwrap_or("unknown");
                let prev = wr.get("prev_available").and_then(|x| x.as_bool()).unwrap_or(false);
                println!("  Website build:  current={cur}  rollback_ready={prev}");
            }
            if let Some(changes) = v["live_changes"].as_array() {
                println!("\nRecent live changes ({}):", changes.len().min(12));
                for ch in changes.iter().take(12) {
                    println!(
                        "  {}  {:<12} {:<14} {:<12} {:<20} {}",
                        ch["ts"].as_str().unwrap_or(""),
                        ch["who"].as_str().unwrap_or(""),
                        ch["map"].as_str().unwrap_or(""),
                        short_hash(ch["hash"].as_str().unwrap_or("")),
                        ch["result"].as_str().unwrap_or(""),
                        ch["what"].as_str().unwrap_or("")
                    );
                }
            }
            Ok(())
        }
        ["handover", name, rest @ ..] => {
            let mut wait = std::time::Duration::from_secs(600);
            let mut json = false;
            let mut i = 0;
            while i < rest.len() {
                match (rest[i], rest.get(i + 1)) {
                    ("--wait-players", Some(v)) => {
                        wait = std::time::Duration::from_secs(v.parse().map_err(|_| "invalid --wait-players seconds")?);
                        i += 1;
                    }
                    ("--json", _) => json = true,
                    (other, _) => return Err(format!("unknown option '{other}'; usage: ark gate handover <map|testmap> [--wait-players <secs>] [--json]")),
                }
                i += 1;
            }
            let site = crate::handover::switch::Site::resolve(c, name)?;
            let tm = crate::handover::switch::run_blocking(c, &site, wait)?;
            if json {
                println!("{}", serde_json::to_string(&tm).unwrap_or_default());
            } else {
                println!("{}", tm.summary());
            }
            if tm.lost.is_empty() { Ok(()) } else { Err(format!("players lost state: {}", tm.lost.join("; "))) }
        }
        ["log", rest @ ..] => {
            let n = rest.first().and_then(|s| s.parse::<usize>().ok()).unwrap_or(30);
            for ch in read_live_changes(&gdir, n) {
                println!(
                    "{}  {:<12} {:<14} {:<12} {:<22} {} ({})",
                    ch.ts,
                    ch.who,
                    ch.map,
                    short_hash(&ch.hash),
                    ch.result,
                    ch.what,
                    ch.detail
                );
            }
            Ok(())
        }
        ["unblock", hash] => {
            let removed = unblock_artifact(&gdir, hash)?;
            if removed {
                record_live_change(c, &default_actor(), "cluster", "unblock", "unblocked artifact hash", hash, "unblocked", "manual owner unblock");
                println!("unblocked {}", short_hash(hash));
            } else {
                println!("hash {} was not blocked", short_hash(hash));
            }
            Ok(())
        }
        ["verify", rest @ ..] => super::verify::cmd_gate_verify(c, rest),
        ["verify-dlopen", rest @ ..] => super::verify::cmd_gate_verify_dlopen(rest),
        ["reset-breaker", map_arg] => {
            let map = c.resolve_map(map_arg)?.map;
            let p = c.map_dir(&map).join("crash-breaker.json");
            let _ = std::fs::remove_file(&p);
            record_live_change(c, &default_actor(), &map, "reset_breaker", "cleared crash-loop circuit breaker", "", "cleared", "ready to start");
            println!("cleared crash-loop breaker for {map}");
            Ok(())
        }
        _ => Err("usage: ark gate [status | log [N] | verify <all|arkfix|livemods> ... | unblock <sha256> | reset-breaker <map> | handover <map|testmap> [--wait-players <secs>] [--json]]".into()),
    }
}

pub fn gate_status_json(c: &Config) -> Value {
    let gdir = c.gate_dir();
    let mut passes: Vec<PassRecord> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(passes_dir(&gdir)) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("pass") {
                if let Ok(raw) = std::fs::read_to_string(&p) {
                    passes.push(parse_pass_record(&raw));
                }
            }
        }
    }
    passes.sort_by(|a, b| b.passed_at.cmp(&a.passed_at));

    let mut blocked: Vec<BlockRecord> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(blocked_dir(&gdir)) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("block") {
                if let Ok(raw) = std::fs::read_to_string(&p) {
                    blocked.push(parse_block_record(&raw, ""));
                }
            }
        }
    }
    blocked.sort_by(|a, b| b.blocked_at.cmp(&a.blocked_at));

    let mut map_alerts: Vec<Value> = Vec::new();
    for m in c.cluster_maps() {
        let mdir = c.map_dir(&m.map);
        let refusal = read_json_file(&mdir.join(GATE_REFUSAL_JSON));
        let rollback = read_json_file(&mdir.join("last-rollback.json"));
        let breaker = read_json_file(&mdir.join("crash-breaker.json"));
        if refusal.is_some() || rollback.is_some() || breaker.is_some() {
            map_alerts.push(json!({
                "map": m.map,
                "title": m.title,
                "refusal": refusal,
                "last_rollback": rollback,
                "crash_breaker": breaker,
            }));
        }
    }

    let rel_dir = c.releases_dir();
    let cur_rel = read_json_file(&rel_dir.join("current.json"));
    let prev_rel = read_json_file(&rel_dir.join("prev.json"));
    let live_rel = super::release::load_live_release(&rel_dir);

    json!({
        "passes": passes,
        "blocked": blocked,
        "live_changes": read_live_changes(&gdir, 100),
        "alerts": map_alerts,
        "live_release": live_rel,
        "web_release": {
            "current": cur_rel,
            "previous": prev_rel,
            "prev_available": rel_dir.join("ark.prev").exists(),
        }
    })
}
