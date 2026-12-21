//! `ark reload-check <testmap>`: a server reload must be seamless for everyone on the map.
//!
//! Connects arkswarm bots (real UDP clients) to a prod-gate testmap, measures how long the server
//! goes quiet for each of them in normal play, then reloads both server libraries the way a live
//! reload does (`ark promote all --testmap`: a hot swap in place, players on) and fails if any bot
//! was disconnected or went without server packets for longer than the budget while it ran.
//! The libraries swapped in are the given ones (default: what the testmap runs now) plus a unique
//! trailer, so every run swaps both even when the code is unchanged.
use super::store::{PassRecord, SwapRecord, append_swap_record, read_pass, record_pass};
use super::swarm::{SwarmSession, find_arkswarm_bin};
use crate::config::Config;
use crate::testmap;
use crate::util::{now_unix, read_json_file};
use ark_contracts::paths::{ARKFIX_LOADED_JSON, LIVEMODS_LOADED_JSON};
use ark_contracts::sha256::{sha256_file, short_hash};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Longest a client may go without a server packet while a reload runs. Normal play on a
/// populated TheIsland copy already has gaps up to the fork of a background autosave (58-95 ms
/// on the live map, Dec 21 2026), which nobody notices; a reload may be no worse.
pub const DEFAULT_BUDGET_MS: f64 = 100.0;
const DEFAULT_BOTS: u32 = 2;
const DEFAULT_BASELINE_S: u64 = 20;
const DEFAULT_AFTER_S: u64 = 10;
/// Gaps in the first seconds after joining belong to the join, not to play.
const JOIN_SETTLE_MS: u64 = 3_000;

const USAGE: &str = "usage: ark reload-check <testmap> [--arkfix <so>] [--livemods <so>] [--bots <n>] [--baseline <secs>] [--after <secs>] [--budget-ms <ms>] [--json]
  reloads both server libraries on a --prod-gate --supervised testmap through `ark promote all --testmap`
  with arkswarm bots connected; fails if a bot is disconnected or waits longer than the budget
  (default 100 ms) for a server packet while the reload runs";

/// One bot as the swarm saw it: how it ended and every inbound gap of 50 ms or more.
#[derive(Debug, Clone, PartialEq)]
pub struct BotGapView {
    pub bot_id: u32,
    pub disconnected: Option<String>,
    pub in_world_at_ms: Option<u64>,
    /// `(unix ms the gap ended, gap ms)`.
    pub gaps: Vec<(u64, f64)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BotVerdict {
    pub bot_id: u32,
    /// Longest gap in play before the reload (0 when none reached 50 ms).
    pub baseline_max_ms: f64,
    /// Longest gap that overlapped the reload (0 when none reached 50 ms).
    pub reload_max_ms: f64,
    /// Gaps that overlapped the reload: `(ms after the reload started that the gap ended, gap ms)`.
    pub reload_gaps: Vec<(i64, f64)>,
    pub disconnected: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub pass: bool,
    pub bots: Vec<BotVerdict>,
    pub reasons: Vec<String>,
}

/// The per-bot part of an `arkswarm run --out` report.
pub fn bots_from_report(report: &Value) -> Vec<BotGapView> {
    let Some(bots) = report["bots"].as_array() else { return Vec::new() };
    bots.iter()
        .map(|b| {
            let stage = b["final_stage"].as_str().unwrap_or("unknown");
            let disconnected = match b["failure_reason"].as_str() {
                Some(why) => Some(why.to_string()),
                None if stage != "in_world" => Some(format!("ended {stage}")),
                None => None,
            };
            let g = &b["gaps_in"];
            BotGapView {
                bot_id: b["bot_id"].as_u64().unwrap_or(0) as u32,
                disconnected,
                in_world_at_ms: g["in_world_at_unix_ms"].as_u64(),
                gaps: g["gaps"]
                    .as_array()
                    .map(|v| v.iter().filter_map(|p| Some((p[0].as_u64()?, p[1].as_f64()?))).collect())
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// The verdict: every expected bot was in the world, nobody was disconnected, the reload itself
/// succeeded, and no bot's gap overlapping `[reload.0, reload.1 + tail_ms]` exceeds `budget_ms`.
pub fn judge(bots: &[BotGapView], expected: u32, reload: (u64, u64), tail_ms: u64, budget_ms: f64, reload_result: &Result<(), String>) -> Verdict {
    let mut reasons = Vec::new();
    if let Err(e) = reload_result {
        reasons.push(format!("the reload itself failed: {e}"));
    }
    if (bots.len() as u32) < expected {
        reasons.push(format!("only {} of {expected} bots reported", bots.len()));
    }
    let (start, end) = (reload.0, reload.1 + tail_ms);
    let mut out = Vec::new();
    for b in bots {
        let Some(joined) = b.in_world_at_ms else {
            reasons.push(format!("bot {} never got into the world", b.bot_id));
            continue;
        };
        let baseline_max_ms =
            b.gaps.iter().filter(|(t, _)| *t >= joined + JOIN_SETTLE_MS && *t < start).map(|(_, g)| *g).fold(0.0, f64::max);
        let reload_gaps: Vec<(i64, f64)> = b
            .gaps
            .iter()
            .filter(|(t, g)| *t >= start && (*t as f64 - g) <= end as f64)
            .map(|(t, g)| (*t as i64 - start as i64, *g))
            .collect();
        let reload_max_ms = reload_gaps.iter().map(|(_, g)| *g).fold(0.0, f64::max);
        if let Some(why) = &b.disconnected {
            reasons.push(format!("bot {} was disconnected: {why}", b.bot_id));
        }
        if reload_max_ms > budget_ms {
            reasons.push(format!("bot {} waited {reload_max_ms:.0} ms for a server packet during the reload (budget {budget_ms:.0} ms)", b.bot_id));
        }
        out.push(BotVerdict { bot_id: b.bot_id, baseline_max_ms, reload_max_ms, reload_gaps, disconnected: b.disconnected.clone() });
    }
    Verdict { pass: reasons.is_empty(), bots: out, reasons }
}

fn ms_or_under(ms: f64) -> String {
    if ms <= 0.0 { "<50 ms".to_string() } else { format!("{ms:.0} ms") }
}

pub fn format_verdict(v: &Verdict, budget_ms: f64) -> String {
    let mut s = String::new();
    for b in &v.bots {
        let gaps = b.reload_gaps.iter().map(|(t, g)| format!("{g:.0} ms ending at +{:.2} s", *t as f64 / 1000.0)).collect::<Vec<_>>();
        s.push_str(&format!(
            "[reload-check] bot {}: normal play max gap {}, during the reload max gap {}{}{}\n",
            b.bot_id,
            ms_or_under(b.baseline_max_ms),
            ms_or_under(b.reload_max_ms),
            if gaps.is_empty() { String::new() } else { format!(" ({})", gaps.join(", ")) },
            match &b.disconnected {
                Some(why) => format!(", DISCONNECTED ({why})"),
                None => ", stayed connected".to_string(),
            }
        ));
    }
    if v.pass {
        s.push_str(&format!("[reload-check] PASS: nobody disconnected, every gap within {budget_ms:.0} ms\n"));
    } else {
        for r in &v.reasons {
            s.push_str(&format!("[reload-check] FAIL: {r}\n"));
        }
    }
    s
}

#[derive(Debug)]
struct Opts {
    name: String,
    arkfix: Option<PathBuf>,
    livemods: Option<PathBuf>,
    bots: u32,
    baseline_s: u64,
    after_s: u64,
    budget_ms: f64,
    json: bool,
}

fn parse(args: &[&str]) -> Result<Opts, String> {
    let mut o = Opts {
        name: String::new(),
        arkfix: None,
        livemods: None,
        bots: DEFAULT_BOTS,
        baseline_s: DEFAULT_BASELINE_S,
        after_s: DEFAULT_AFTER_S,
        budget_ms: DEFAULT_BUDGET_MS,
        json: false,
    };
    let mut i = 0;
    while i < args.len() {
        let val = args.get(i + 1).copied();
        let num = |v: Option<&str>| v.and_then(|v| v.parse::<u64>().ok()).ok_or_else(|| format!("{} needs a number\n{USAGE}", args[i]));
        match args[i] {
            "--arkfix" => o.arkfix = Some(PathBuf::from(val.ok_or(USAGE)?)),
            "--livemods" => o.livemods = Some(PathBuf::from(val.ok_or(USAGE)?)),
            "--bots" => o.bots = num(val)?.max(1) as u32,
            "--baseline" => o.baseline_s = num(val)?,
            "--after" => o.after_s = num(val)?,
            "--budget-ms" => o.budget_ms = num(val)? as f64,
            "--json" => {
                o.json = true;
                i += 1;
                continue;
            }
            a if !a.starts_with('-') && o.name.is_empty() => {
                o.name = a.to_string();
                i += 1;
                continue;
            }
            other => return Err(format!("unknown option '{other}'\n{USAGE}")),
        }
        i += 2;
    }
    if o.name.is_empty() {
        return Err(USAGE.into());
    }
    Ok(o)
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// A copy of `src` with a trailer only this run has: same code, new sha256.
fn write_variant(src: &Path, dst: &Path, tag: &str) -> Result<String, String> {
    let mut bytes = std::fs::read(src).map_err(|e| format!("read {}: {e}", src.display()))?;
    bytes.extend_from_slice(format!("\0openark-reload-check {tag}\0").as_bytes());
    std::fs::write(dst, &bytes).map_err(|e| format!("write {}: {e}", dst.display()))?;
    sha256_file(dst)
}

/// Why the base library may be reloaded on this testmap: it runs there now, or it passed staging.
fn base_ok(c: &Config, tm: &testmap::TestMapEntry, kind: &str, base: &str) -> Option<String> {
    let receipt = if kind == "arkfix" { ARKFIX_LOADED_JSON } else { LIVEMODS_LOADED_JSON };
    if read_json_file(&tm.state_dir.join(receipt)).is_some_and(|v| v["sha256"].as_str() == Some(base)) {
        return Some(format!("runs on {} now", tm.name));
    }
    for gdir in [c.gate_dir(), tm.dir.join("gate")] {
        if read_pass(&gdir, kind, &tm.map, base).is_some_and(|p| p.client_connected && p.save_copied) {
            return Some(format!("passed staging ({})", gdir.display()));
        }
    }
    None
}

pub fn cmd_reload_check(c: &Config, args: &[&str]) -> Result<(), String> {
    let o = parse(args)?;
    let tm = testmap::find(&c.ark_dir, &o.name).ok_or_else(|| format!("no testmap called '{}'", o.name))?;
    if !tm.is_running() {
        return Err(format!("testmap '{}' is not running", tm.name));
    }
    let tag = format!("{}-{}", now_unix(), std::process::id());
    let run_dir = tm.dir.join("reload-check").join(&tag);
    std::fs::create_dir_all(&run_dir).map_err(|e| format!("create {}: {e}", run_dir.display()))?;
    let gate = tm.dir.join("gate");
    let mut libs: Vec<(String, PathBuf)> = Vec::new();
    let mut from_hashes: Vec<(String, String)> = Vec::new();
    let mut to_hashes: Vec<(String, String)> = Vec::new();
    for (kind, given, running) in [("livemods", &o.livemods, &tm.livemods_so), ("arkfix", &o.arkfix, &tm.arkfix_so)] {
        let src = given.clone().unwrap_or_else(|| running.clone());
        let base = sha256_file(&src)?;
        let why = base_ok(c, &tm, kind, &base)
            .ok_or_else(|| format!("{kind} {} neither runs on {} nor passed staging; stage it first", short_hash(&base), tm.name))?;
        let dst = run_dir.join(format!("lib{kind}.so"));
        let hash = write_variant(&src, &dst, &tag)?;
        from_hashes.push((kind.to_string(), short_hash(&base).to_string()));
        to_hashes.push((kind.to_string(), short_hash(&hash).to_string()));
        record_pass(
            &gate,
            &PassRecord {
                kind: kind.to_string(),
                map: tm.map.clone(),
                hash: hash.clone(),
                mod_id: None,
                client_connected: true,
                save_copied: true,
                testmap: tm.name.clone(),
                passed_at: now_unix(),
                by: "reload-check".into(),
                detail: format!("reload-check copy of {} {} (+ trailer); the base {why}", kind, short_hash(&base)),
                client_kind: "reload-check".into(),
            },
        )?;
        println!("[reload-check] {kind} {} -> {} (same code, new trailer); base {why}", short_hash(&base), short_hash(&hash));
        libs.push((kind.to_string(), dst));
    }

    let bin = find_arkswarm_bin(&c.ark_dir).ok_or("arkswarm not found next to ark or in /srv/ark/bin")?;
    let mut swarm = SwarmSession::start(&bin, &tm, &tm.map, o.bots)?;
    let join_ms = swarm.wait_in_world()?;
    println!("[reload-check] {} arkswarm bots in the world on '{}' in {join_ms} ms; {} s of normal play first", o.bots, tm.name, o.baseline_s);
    std::thread::sleep(Duration::from_secs(o.baseline_s));

    let ark = std::env::current_exe().map_err(|e| e.to_string())?;
    let lib = |k: &str| libs.iter().find(|(kind, _)| kind == k).map(|(_, p)| p.display().to_string()).unwrap_or_default();
    let t0 = unix_ms();
    println!("[reload-check] reload: ark promote all --testmap {}", tm.name);
    let out = Command::new(&ark)
        .args(["promote", "all", "--arkfix", &lib("arkfix"), "--livemods", &lib("livemods"), "--testmap", &tm.name, "--by", "reload-check"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("run {}: {e}", ark.display()))?;
    let t1 = unix_ms();
    let promote_log = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    for l in promote_log.lines().filter(|l| !l.trim().is_empty()) {
        println!("  {l}");
    }
    let reload_result = if out.status.success() { Ok(()) } else { Err(format!("ark promote exited with {}", out.status)) };
    println!("[reload-check] reload took {} ms; {} s more play", t1 - t0, o.after_s);
    std::thread::sleep(Duration::from_secs(o.after_s));

    let report = swarm.finish_raw()?;
    let bots = bots_from_report(&report);
    let verdict = judge(&bots, o.bots, (t0, t1), o.after_s * 1000, o.budget_ms, &reload_result);
    let connected_after = verdict.bots.iter().filter(|b| b.disconnected.is_none()).count() as u32;
    let drops = o.bots.saturating_sub(connected_after);
    let worst_gap_ms = verdict.bots.iter().map(|b| b.reload_max_ms).fold(0.0_f64, f64::max);
    let hash_of = |v: &[(String, String)], k: &str| v.iter().find(|(x, _)| x == k).map(|(_, h)| h.clone());
    let swap_rec = SwapRecord {
        ts: crate::util::stamp(),
        ts_unix: now_unix(),
        actor: "reload-check".into(),
        map: tm.name.clone(),
        source: "reload-check".into(),
        mode: "hotswap".into(),
        from_arkfix: hash_of(&from_hashes, "arkfix"),
        to_arkfix: hash_of(&to_hashes, "arkfix"),
        from_livemods: hash_of(&from_hashes, "livemods"),
        to_livemods: hash_of(&to_hashes, "livemods"),
        duration_ms: t1 - t0,
        players_before: Some(o.bots),
        players_after: Some(connected_after),
        drops: Some(drops),
        worst_gap_ms: Some(worst_gap_ms),
        errors: verdict.reasons.clone(),
        fell_back: false,
        rolled_back: false,
        ok: verdict.pass,
        detail: format!("budget {:.0} ms; {} bots", o.budget_ms, o.bots),
    };
    append_swap_record(&run_dir, &swap_rec);
    append_swap_record(&c.gate_dir(), &swap_rec);
    let summary = json!({
        "testmap": tm.name,
        "bots": o.bots,
        "budget_ms": o.budget_ms,
        "reload_ms": t1 - t0,
        "pass": verdict.pass,
        "reasons": verdict.reasons,
        "per_bot": verdict.bots.iter().map(|b| json!({
            "bot_id": b.bot_id,
            "baseline_max_ms": b.baseline_max_ms,
            "reload_max_ms": b.reload_max_ms,
            "reload_gaps": b.reload_gaps,
            "disconnected": b.disconnected,
        })).collect::<Vec<_>>(),
        "promote": promote_log,
    });
    let _ = std::fs::write(run_dir.join("result.json"), format!("{summary:#}\n"));
    if o.json {
        println!("{summary}");
    }
    print!("{}", format_verdict(&verdict, o.budget_ms));
    if verdict.pass { Ok(()) } else { Err(format!("RELOAD CHECK FAILED on {}: {}", tm.name, verdict.reasons.join("; "))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot(id: u32, gaps: &[(u64, f64)]) -> BotGapView {
        BotGapView { bot_id: id, disconnected: None, in_world_at_ms: Some(1_000), gaps: gaps.to_vec() }
    }

    #[test]
    fn a_reload_freeze_past_the_budget_fails_and_normal_play_does_not_count() {
        // Reload ran 20_000..21_000 ms, 2 s tail. A 900 ms SaveWorld freeze ended at 20_950.
        let bots = [bot(0, &[(10_000, 95.0), (20_950, 900.0)]), bot(1, &[(10_000, 60.0), (21_500, 70.0)])];
        let v = judge(&bots, 2, (20_000, 21_000), 2_000, 100.0, &Ok(()));
        assert!(!v.pass);
        assert_eq!(v.bots[0].baseline_max_ms, 95.0);
        assert_eq!(v.bots[0].reload_max_ms, 900.0);
        assert_eq!(v.bots[0].reload_gaps, vec![(950, 900.0)]);
        assert_eq!(v.bots[1].reload_max_ms, 70.0);
        assert_eq!(v.reasons, vec!["bot 0 waited 900 ms for a server packet during the reload (budget 100 ms)".to_string()]);
    }

    #[test]
    fn a_gap_that_started_inside_the_window_counts_even_if_it_ends_after() {
        // Started at 23_900 (inside 20_000..21_000 + 3 s tail), ended at 24_100.
        let v = judge(&[bot(0, &[(24_100, 200.0)])], 1, (20_000, 21_000), 3_000, 100.0, &Ok(()));
        assert_eq!(v.bots[0].reload_max_ms, 200.0);
        // One that started after the tail does not.
        let v = judge(&[bot(0, &[(24_500, 200.0)])], 1, (20_000, 21_000), 3_000, 100.0, &Ok(()));
        assert!(v.pass, "{:?}", v.reasons);
    }

    #[test]
    fn disconnects_missing_bots_and_a_failed_reload_fail_even_with_small_gaps() {
        let mut gone = bot(1, &[]);
        gone.disconnected = Some("server silent timeout (>15s no packets)".into());
        let never = BotGapView { bot_id: 2, disconnected: None, in_world_at_ms: None, gaps: vec![] };
        let v = judge(&[bot(0, &[]), gone, never], 4, (20_000, 21_000), 0, 100.0, &Err("ark promote exited with 1".into()));
        assert!(!v.pass);
        assert_eq!(
            v.reasons,
            vec![
                "the reload itself failed: ark promote exited with 1".to_string(),
                "only 3 of 4 bots reported".to_string(),
                "bot 1 was disconnected: server silent timeout (>15s no packets)".to_string(),
                "bot 2 never got into the world".to_string(),
            ]
        );
    }

    #[test]
    fn a_smooth_reload_passes() {
        let bots = [bot(0, &[(20_500, 55.0)]), bot(1, &[])];
        let v = judge(&bots, 2, (20_000, 21_000), 2_000, 100.0, &Ok(()));
        assert!(v.pass);
        let text = format_verdict(&v, 100.0);
        assert!(text.contains("bot 0: normal play max gap <50 ms, during the reload max gap 55 ms (55 ms ending at +0.50 s), stayed connected"), "{text}");
        assert!(text.contains("PASS"));
    }

    #[test]
    fn reads_bots_from_an_arkswarm_report() {
        let report = json!({"bots": [
            {"bot_id": 0, "final_stage": "in_world", "failure_reason": null,
             "gaps_in": {"in_world_at_unix_ms": 5, "ended_at_unix_ms": 9, "max_gap_ms": 60.0, "gaps": [[7, 60.0]]}},
            {"bot_id": 1, "final_stage": "closed", "failure_reason": null, "gaps_in": {"in_world_at_unix_ms": null, "gaps": []}}
        ]});
        let bots = bots_from_report(&report);
        assert_eq!(bots[0], BotGapView { bot_id: 0, disconnected: None, in_world_at_ms: Some(5), gaps: vec![(7, 60.0)] });
        assert_eq!(bots[1].disconnected.as_deref(), Some("ended closed"));
        assert!(bots_from_report(&json!({})).is_empty());
    }

    #[test]
    fn parses_options() {
        let o = parse(&["reloadchk", "--bots", "3", "--budget-ms", "150", "--json"]).unwrap();
        assert_eq!((o.name.as_str(), o.bots, o.budget_ms, o.json), ("reloadchk", 3, 150.0, true));
        assert!(parse(&[]).is_err());
        assert!(parse(&["a", "--bots"]).is_err());
    }
}
