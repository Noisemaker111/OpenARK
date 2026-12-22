//! `ark promote`: canary-first rollout (in-place hot-swap or handover) with auto-rollback on failure.
use super::plan::{
    ApplyMode, HANDOVER_CONCURRENCY, RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, ReceiptCheck, RollbackAction,
    RolloutPlan, TargetState, check_hotswap_receipt, library_is_current, plan_apply_mode,
    plan_arkfix_rollback, plan_rollout, retry_rcon, run_bounded,
};
use super::rollback::{arkfix_so_supports_hotswap, rolled_back_since};
use super::store::{
    ChangePart, PendingChange, SaveOutcome, SwapRecord, append_swap_record, atomic_copy,
    block_artifact, canary_window_secs, check_blocked, check_pass, clear_pending_change,
    crash_window_secs, default_actor, find_fatal_log_lines, parse_worst_frame_gap_ms,
    ping_arkfix, read_log_from, read_pass, read_pending_change, read_tail_crash_reason,
    restore_known_good, seed_map_libraries, snapshot_known_good, target_supports_hotswap,
    write_pending_change,
};
use super::target::{PromoteTarget, promote_targets, witness_targets};
use crate::config::{self, Config};
use crate::util::{now_unix, read_json_file};
use crate::wait::{self, DirWatch};
use ark_contracts::gate::pass_is_per_build;
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::{
    ARKFIX_LOADED_JSON, FAST_SPAWNS_MODE, LIVE_MODS_TXT, LIVEMODS_LOADED_JSON, good_dir, staging_dir,
};
use ark_contracts::sha256::{
    hash_mod, hash_spawns_mode, normalize_spawns_mode, sha256_file as hash_file, short_hash,
};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CANARY_AUTOSAVE_LIMIT_SECS: u64 = 90;
/// Budget for in-process hot-swap confirmation on idle 3 Hz / zswap-compressed maps (e.g. Gen2).
/// Process death fails immediately via liveness check instead of waiting for this ceiling.
const HOTSWAP_RECEIPT_TIMEOUT: Duration = Duration::from_secs(25);
const HOTSWAP_PING_TIMEOUT: Duration = Duration::from_secs(10);

const PROMOTE_USAGE: &str = "usage:
  ark promote all [--livemods <so>] [--arkfix <so>] [--maps <m1,m2>|all] [--canary <map>] [--dry-run [--json]] [--by <who>]
      both libraries (default /srv/ark/gate/staging/), only on maps not already running them: one canary, then every other map at once;
      players stay on: hot swap in place, else a seamless handover (players moved to a new server, nothing lost)
  ark promote <livemods|arkfix|mod|spawns> <artifact> [--maps <m1,m2>|all] [--canary <map>] [--soak <secs>] [--window <secs>] [--dry-run] [--by <who>]
  ark promote <kind> <artifact> | all --testmap <prod-gate testmap> [--soak <secs>] [--window <secs>]   (proof on a stand-in live map)";

#[derive(Debug, Clone)]
struct Change {
    kind: String,
    artifact: String,
    hash: String,
    mod_id: Option<String>,
    what: String,
}

impl Change {
    fn resolve(c: &Config, kind: &str, artifact: &str) -> Result<Self, String> {
        let (hash, mod_id, what) = match kind {
            "livemods" | "arkfix" => (hash_file(Path::new(artifact))?, None, format!("promote {kind} {}", Path::new(artifact).display())),
            "mod" => {
                if !config::valid_mod_id(artifact) {
                    return Err(format!("invalid mod id '{artifact}'"));
                }
                let mods_dir = c.server_dir().join("ShooterGame/Content/Mods");
                (hash_mod(&mods_dir, artifact)?, Some(artifact.to_string()), format!("promote mod {artifact}"))
            }
            "spawns" => {
                let norm = normalize_spawns_mode(artifact);
                (hash_spawns_mode(&norm), None, format!("promote spawns '{norm}'"))
            }
            _ => return Err(format!("unknown promote kind '{kind}'; expected livemods, arkfix, mod, spawns, or all")),
        };
        Ok(Self { kind: kind.to_string(), artifact: artifact.to_string(), hash, mod_id, what })
    }

    fn is_library(&self) -> bool {
        pass_is_per_build(&self.kind)
    }

    fn order(&self) -> u8 {
        match self.kind.as_str() {
            "livemods" => 0,
            "mod" => 1,
            "spawns" => 2,
            _ => 3,
        }
    }

    fn receipt_file(&self) -> &'static str {
        if self.kind == "arkfix" { ARKFIX_LOADED_JSON } else { LIVEMODS_LOADED_JSON }
    }

    fn ping_key(&self) -> &'static str {
        if self.kind == "arkfix" { "arkfix_sha256" } else { "livemods_sha256" }
    }
}

#[derive(Debug, Default)]
struct PromoteOpts {
    maps_spec: Option<String>,
    canary: Option<String>,
    testmap: Option<String>,
    soak_secs: u64,
    window: Option<u64>,
    by: String,
    dry_run: bool,
    json: bool,
    allow_handover: bool,
    arkfix: Option<String>,
    livemods: Option<String>,
}

fn parse_promote_opts(c: &Config, args: &[&str], allow_libs: bool) -> Result<PromoteOpts, String> {
    let mut o = PromoteOpts { soak_secs: 1, by: default_actor(), ..Default::default() };
    let mut i = 0;
    while i < args.len() {
        let val = args.get(i + 1).map(|v| v.to_string());
        match (args[i], val) {
            ("--maps", Some(v)) => o.maps_spec = Some(v),
            ("--testmap", Some(v)) => o.testmap = Some(v),
            ("--by", Some(v)) => o.by = v,
            ("--arkfix", Some(v)) if allow_libs => o.arkfix = Some(v),
            ("--livemods", Some(v)) if allow_libs => o.livemods = Some(v),
            ("--canary", Some(v)) => o.canary = Some(c.resolve_map(&v)?.map),
            ("--soak", Some(v)) => o.soak_secs = v.parse().map_err(|_| "invalid --soak seconds")?,
            ("--window", Some(v)) => o.window = Some(v.parse().map_err(|_| "invalid --window seconds")?),
            (flag @ ("--dry-run" | "--json" | "--allow-handover"), _) => {
                if flag == "--dry-run" {
                    o.dry_run = true;
                } else if flag == "--json" {
                    o.json = true;
                } else {
                    o.allow_handover = true;
                }
                i += 1;
                continue;
            }
            (other, _) => return Err(format!("unknown option '{other}' for 'ark promote'")),
        }
        i += 2;
    }
    Ok(o)
}

pub fn cmd_promote(c: &Config, args: &[&str]) -> Result<(), String> {
    match args {
        ["all", rest @ ..] => {
            let o = parse_promote_opts(c, rest, true)?;
            let staging = staging_dir(&c.gate_dir());
            let path = |given: &Option<String>, file: &str| given.clone().unwrap_or_else(|| staging.join(file).display().to_string());
            let changes = vec![
                Change::resolve(c, "livemods", &path(&o.livemods, "liblivemods.so"))?,
                Change::resolve(c, "arkfix", &path(&o.arkfix, "libarkfix.so"))?,
            ];
            run_promote(c, changes, &o)
        }
        [kind, artifact, rest @ ..] if !kind.starts_with('-') => {
            let o = parse_promote_opts(c, rest, false)?;
            run_promote(c, vec![Change::resolve(c, kind, artifact)?], &o)
        }
        _ => Err(PROMOTE_USAGE.into()),
    }
}

fn pass_refusal(gate_dir: &Path, ch: &Change, map: &str) -> Option<String> {
    if let Some(blk) = check_blocked(gate_dir, &ch.hash) {
        return Some(format!("{} {} is BLOCKED ({})", ch.kind, short_hash(&ch.hash), blk.reason));
    }
    match read_pass(gate_dir, &ch.kind, map, &ch.hash) {
        None => Some(format!("{} {} has no staging pass", ch.kind, short_hash(&ch.hash))),
        Some(p) if !p.client_connected || !p.save_copied => Some(format!("{} {} staging pass is incomplete", ch.kind, short_hash(&ch.hash))),
        Some(p) if ch.mod_id.is_some() && p.mod_id != ch.mod_id => Some(format!("mod pass for {} has another mod id", short_hash(&ch.hash))),
        Some(_) => None,
    }
}

fn apply_change_files(c: &Config, t: &PromoteTarget, ch: &Change) -> Result<(), String> {
    let map_dir = &t.map_dir;
    match ch.kind.as_str() {
        "livemods" => {
            atomic_copy(Path::new(&ch.artifact), &t.livemods_dst)?;
            if t.tm.is_some() {
                let _ = atomic_copy(Path::new(&ch.artifact), &map_dir.join("liblivemods.so"));
            }
        }
        "arkfix" => atomic_copy(Path::new(&ch.artifact), &t.arkfix_dst)?,
        "mod" => match &t.tm {
            Some(_) => {
                let path = map_dir.join(LIVE_MODS_TXT);
                let mut list: Vec<String> =
                    std::fs::read_to_string(&path).unwrap_or_default().lines().map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
                if !list.iter().any(|x| *x == ch.artifact) {
                    list.push(ch.artifact.clone());
                }
                atomic_write(&path, &format!("{}\n", list.join("\n")))?;
            }
            None => {
                let mut list = c.mods.clone();
                if !list.iter().any(|x| *x == ch.artifact) {
                    list.push(ch.artifact.clone());
                }
                crate::modinstall::write_live_mods(c, &t.key, &list)?;
            }
        },
        "spawns" => {
            let norm = normalize_spawns_mode(&ch.artifact);
            atomic_write(&map_dir.join(FAST_SPAWNS_MODE), &format!("{norm}\n"))?;
        }
        other => return Err(format!("unknown change kind '{other}'")),
    }
    Ok(())
}

/// How long a promote waits for moved players to be back before checking nothing was lost.
const HANDOVER_PLAYERS_WAIT: Duration = Duration::from_secs(120);

/// Seamless handover onto the new files (players moved, nothing lost); on failure, known-good
/// files go back and a second handover puts the map on them (a failure before the swap leaves
/// the old server running untouched).
fn hand_over_or_restore(c: &Config, t: &PromoteTarget) -> Result<(), String> {
    let site = match &t.tm {
        Some(tm) => crate::handover::switch::Site::testmap(c, tm),
        None => crate::handover::switch::Site::cluster(c, &t.key)?,
    };
    match crate::handover::switch::run_blocking(c, &site, HANDOVER_PLAYERS_WAIT) {
        Ok(tm) if tm.lost.is_empty() => {
            println!("[promote] {}: handover {}", t.label, tm.summary());
            Ok(())
        }
        Ok(tm) => Err(format!("PROMOTE HALTED on {}: handover finished but players lost state: {}", t.label, tm.lost.join("; "))),
        Err(e) => {
            let _ = restore_known_good(&t.gate_dir, &t.map_dir, &t.key);
            clear_pending_change(&t.map_dir);
            if t.active(c) && retry_rcon(RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, std::thread::sleep, |_| t.players(c)).is_err() {
                let _ = crate::handover::switch::run_blocking(c, &site, Duration::ZERO);
            }
            Err(format!("PROMOTE HALTED on {}: handover failed ({e}); restored known-good", t.label))
        }
    }
}

#[derive(Debug, Clone)]
struct ReceiptWaitSpec<'a> {
    kind: &'a str,
    receipt_file: &'a str,
    hash: &'a str,
    prev: Option<&'a Value>,
}

/// Waits via inotify for every library receipt in `specs` to confirm in `map_dir` while checking
/// process liveness (`is_alive`) so a crash fails immediately instead of waiting for `timeout`.
fn wait_hotswap_receipts_live(
    map_dir: &Path,
    specs: &[ReceiptWaitSpec<'_>],
    pid: Option<u32>,
    timeout: Duration,
    mut is_alive: impl FnMut() -> bool,
) -> Result<Vec<(String, u64, u64)>, (String, bool)> {
    if specs.is_empty() {
        return Ok(Vec::new());
    }
    let watch = DirWatch::open(map_dir);
    let t0 = Instant::now();
    let deadline = t0 + timeout;
    let mut confirmed: Vec<Option<(u64, u64)>> = vec![None; specs.len()];

    loop {
        for (i, sp) in specs.iter().enumerate() {
            if confirmed[i].is_some() {
                continue;
            }
            if let Some(v) = read_json_file(&map_dir.join(sp.receipt_file)) {
                match check_hotswap_receipt(&v, sp.prev, sp.hash, pid) {
                    ReceiptCheck::Loaded { generation } => {
                        confirmed[i] = Some((generation, t0.elapsed().as_millis() as u64));
                    }
                    ReceiptCheck::Failed(why) => {
                        return Err((format!("{} reported failure for {}: {why}", sp.receipt_file, short_hash(sp.hash)), true));
                    }
                    ReceiptCheck::Pending => {}
                }
            }
        }
        if confirmed.iter().all(Option::is_some) {
            return Ok(specs
                .iter()
                .zip(confirmed)
                .map(|(sp, c)| {
                    let (g, ms) = c.unwrap();
                    (sp.kind.to_string(), g, ms)
                })
                .collect());
        }
        if !is_alive() {
            return Err(("server process exited or restarted during hot-swap".into(), true));
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            let missing = specs
                .iter()
                .zip(&confirmed)
                .find(|(_, c)| c.is_none())
                .map(|(sp, _)| format!("timed out after {} s waiting for {} to confirm {}", timeout.as_secs(), sp.receipt_file, short_hash(sp.hash)))
                .unwrap_or_else(|| format!("timed out after {} s waiting for hot-swap confirmation", timeout.as_secs()));
            return Err((missing, false));
        }
        if let Some(ref w) = watch {
            let _ = w.poll_names(rem.min(Duration::from_millis(250)));
        } else {
            std::thread::sleep(rem.min(Duration::from_millis(25)));
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum LiveRollbackOutcome {
    StillActive,
    SwappedBack { generation: u64, ms: u64 },
    NeedsRestart { restored_hotswap: bool, reason: String },
}

/// Attempts an in-place rollback of `libarkfix.so` when both the running host and the restored
/// `.so` support hot-swap, avoiding an unnecessary multi-minute handover restart on transient timeouts.
fn rollback_arkfix_live(
    map_dir: &Path,
    arkfix_dst: &Path,
    restored_hash: &str,
    active_now: bool,
    host_now: bool,
    pid_now: Option<u32>,
    prev_receipt: Option<&Value>,
    receipt_timeout: Duration,
    ping_timeout: Duration,
    mut is_alive: impl FnMut() -> bool,
) -> LiveRollbackOutcome {
    let restored_hotswap = !restored_hash.is_empty() && arkfix_so_supports_hotswap(arkfix_dst);
    match plan_arkfix_rollback(active_now, true, host_now, restored_hotswap) {
        RollbackAction::NoRestartNeeded => LiveRollbackOutcome::StillActive,
        RollbackAction::Restart => LiveRollbackOutcome::NeedsRestart {
            restored_hotswap,
            reason: if !active_now {
                "server is not running".into()
            } else if !host_now {
                "running host does not support hot-swap".into()
            } else {
                format!("restored libarkfix.so ({}) cannot hot-swap in place", short_hash(restored_hash))
            },
        },
        RollbackAction::TryHotSwapThenRestart => {
            // First probe what the game thread actually has loaded right now: if the promote timed
            // out before the new `.so` ever swapped in, the restored hash is already live in memory.
            if let Some(ping) = ping_arkfix(map_dir, ping_timeout) {
                if ping["arkfix_sha256"].as_str() == Some(restored_hash) {
                    return LiveRollbackOutcome::StillActive;
                }
            }
            let spec = [ReceiptWaitSpec {
                kind: "arkfix",
                receipt_file: ARKFIX_LOADED_JSON,
                hash: restored_hash,
                prev: prev_receipt,
            }];
            match wait_hotswap_receipts_live(map_dir, &spec, pid_now, receipt_timeout, &mut is_alive) {
                Ok(done) => {
                    let (_, generation, ms) = done[0];
                    if ping_arkfix(map_dir, ping_timeout)
                        .is_some_and(|p| p["arkfix_sha256"].as_str() == Some(restored_hash))
                    {
                        LiveRollbackOutcome::SwappedBack { generation, ms }
                    } else {
                        LiveRollbackOutcome::NeedsRestart {
                            restored_hotswap,
                            reason: format!(
                                "hot-swap rollback to {} did not confirm via arkfix-ping",
                                short_hash(restored_hash)
                            ),
                        }
                    }
                }
                Err((why, _)) => LiveRollbackOutcome::NeedsRestart {
                    restored_hotswap,
                    reason: format!("hot-swap rollback to {} failed ({why})", short_hash(restored_hash)),
                },
            }
        }
    }
}

fn restart_promote_target(c: &Config, t: &PromoteTarget) -> Result<(), String> {
    if let Some(ref tm) = t.tm {
        let st = crate::testmap::user_systemd_cmd("systemctl")
            .args(["restart", &tm.unit])
            .stdin(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        return if st.success() { Ok(()) } else { Err(format!("systemctl --user restart {} failed", tm.unit)) };
    }
    let ark = c.ark_dir.join("bin/ark");
    if Command::new(&ark).args(["restart", &t.key]).stdin(Stdio::null()).status().is_ok_and(|s| s.success()) {
        return Ok(());
    }
    let st = Command::new("systemctl")
        .args(["restart", &c.unit(&t.key)])
        .stdin(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if st.success() { Ok(()) } else { Err(format!("systemctl restart {} failed", c.unit(&t.key))) }
}

struct Failure {
    why: String,
    block: bool,
}

fn print_plan(p: &RolloutPlan) {
    let list = |v: &[String]| if v.is_empty() { "-".to_string() } else { v.join(", ") };
    println!(
        "[promote] plan: canary [{}] -> in place at once [{}], handover {HANDOVER_CONCURRENCY} at a time [{}]; already current [{}]",
        list(&p.canaries),
        list(&p.in_place),
        list(&p.handover),
        list(&p.current)
    );
    if let Some(m) = &p.proven_by {
        println!("[promote] canary: {m} already runs these artifacts empty, past its crash window (proven)");
    }
}

fn run_promote(c: &Config, mut changes: Vec<Change>, o: &PromoteOpts) -> Result<(), String> {
    let t_start = Instant::now();
    changes.sort_by_key(Change::order);
    let targets = promote_targets(c, o.maps_spec.as_deref(), o.canary.as_deref(), o.testmap.as_deref())?;
    let new_arkfix_hotswap = changes.iter().find(|ch| ch.kind == "arkfix").is_none_or(|ch| arkfix_so_supports_hotswap(Path::new(&ch.artifact)));

    let witnesses = witness_targets(c, o.maps_spec.as_deref(), o.testmap.as_deref(), &targets);
    let state_of = |t: &PromoteTarget| -> TargetState {
        let pid = t.pid(c);
        let needed: Vec<String> = changes
            .iter()
            .filter(|ch| {
                !ch.is_library() || {
                    let dst = if ch.kind == "arkfix" { &t.arkfix_dst } else { &t.livemods_dst };
                    let receipt = read_json_file(&t.map_dir.join(ch.receipt_file()));
                    !library_is_current(&ch.hash, hash_file(dst).ok().as_deref(), receipt.as_ref(), pid)
                }
            })
            .map(|ch| ch.kind.clone())
            .collect();
        let kinds: Vec<&str> = needed.iter().map(String::as_str).collect();
        let mode = plan_apply_mode(&kinds, target_supports_hotswap(&t.map_dir, pid), new_arkfix_hotswap);
        let settled = read_pending_change(&t.map_dir).is_none();
        // A current map only matters as a proven canary, which needs it settled and confirmed empty.
        let players = match (needed.is_empty(), settled) {
            (false, _) => t.players(c).unwrap_or(0),
            (true, true) => t.players(c).unwrap_or(usize::MAX),
            (true, false) => 0,
        };
        TargetState { label: t.label.clone(), players, needed, mode, settled }
    };
    let (states, witness_states): (Vec<TargetState>, Vec<TargetState>) = std::thread::scope(|s| {
        let a: Vec<_> = targets.iter().map(|t| s.spawn(|| state_of(t))).collect();
        let b: Vec<_> = witnesses.iter().map(|t| s.spawn(|| state_of(t))).collect();
        (a.into_iter().map(|h| h.join().unwrap()).collect(), b.into_iter().map(|h| h.join().unwrap()).collect())
    });

    let mut refusals: Vec<String> = Vec::new();
    for (t, st) in targets.iter().zip(&states) {
        for ch in changes.iter().filter(|ch| st.needed.contains(&ch.kind)) {
            if o.dry_run {
                if let Some(why) = pass_refusal(&t.gate_dir, ch, &t.key) {
                    if !refusals.contains(&why) {
                        refusals.push(why);
                    }
                }
            } else if let Err(e) = check_pass(&t.gate_dir, &ch.kind, &t.key, &ch.hash, ch.mod_id.as_deref()) {
                t.record(c, &o.by, "gate_refused", &ch.what, &ch.hash, "refused", &e);
                return Err(e);
            }
        }
    }

    let explicit = o.canary.as_deref().filter(|m| states.iter().any(|s| s.label == *m && !s.needed.is_empty()));
    let plan = plan_rollout(&states, &witness_states, explicit, o.testmap.is_none());
    let t_plan = t_start.elapsed().as_millis() as u64;
    let maps_for = |kind: &str| states.iter().filter(|s| s.needed.iter().any(|k| k == kind)).map(|s| s.label.clone()).collect::<Vec<_>>();
    let describe = |ch: &Change| {
        let maps = maps_for(&ch.kind);
        format!(
            "{} {}: {}",
            ch.kind,
            short_hash(&ch.hash),
            if maps.is_empty() { "every target already runs it".to_string() } else { format!("changes on [{}]", maps.join(", ")) }
        )
    };
    if o.dry_run {
        let (plan_ok, plan_err) = match &plan {
            Ok(p) => (Some(p), None),
            Err(e) => (None, Some(e.clone())),
        };
        if o.json {
            let gdir = targets.first().map(|t| t.gate_dir.clone()).unwrap_or_else(|| c.gate_dir());
            let v = json!({
                "changes": changes.iter().map(|ch| json!({
                    "kind": ch.kind,
                    "artifact": ch.artifact,
                    "hash": ch.hash,
                    "maps": maps_for(&ch.kind),
                    "blocked": check_blocked(&gdir, &ch.hash).is_some(),
                    "passed": maps_for(&ch.kind).first().is_none_or(|m| pass_refusal(&gdir, ch, m).is_none()),
                })).collect::<Vec<_>>(),
                "canaries": plan_ok.map(|p| p.canaries.clone()).unwrap_or_default(),
                "in_place": plan_ok.map(|p| p.in_place.clone()).unwrap_or_default(),
                "handover": plan_ok.map(|p| p.handover.clone()).unwrap_or_default(),
                "current": plan_ok.map(|p| p.current.clone()).unwrap_or_default(),
                "proven_by": plan_ok.and_then(|p| p.proven_by.clone()),
                "refusals": refusals.iter().cloned().chain(plan_err.clone()).collect::<Vec<_>>(),
                "plan_ms": t_plan,
            });
            println!("{v}");
        } else {
            for ch in &changes {
                println!("[promote] {}", describe(ch));
            }
            if let Some(p) = plan_ok {
                print_plan(p);
            }
            for r in refusals.iter().chain(plan_err.iter()) {
                println!("[promote] REFUSED: {r}");
            }
            println!("[promote] --dry-run: nothing changed (planned in {t_plan} ms)");
        }
        return Ok(());
    }
    let plan = plan?;
    for ch in &changes {
        println!("[promote] {}", describe(ch));
    }
    print_plan(&plan);

    let started = now_unix();
    let apply_target = |label: &str, is_canary: bool| -> Result<(), String> {
        let (t, st) = targets.iter().zip(&states).find(|(t, _)| t.label == label).ok_or_else(|| format!("no target {label}"))?;
        let needed: Vec<&Change> = changes.iter().filter(|ch| st.needed.contains(&ch.kind)).collect();
        let has_players = st.players > 0;
        if let Some((m, why)) = targets.iter().find_map(|x| rolled_back_since(&x.map_dir, started).map(|w| (x.label.clone(), w))) {
            return Err(format!("PROMOTE HALTED before {}: {m} rolled back during this rollout ({why})", t.label));
        }
        // A handover saves inside its own pause; an in-place swap saves first.
        let save_note = if st.mode == ApplyMode::Handover {
            if has_players { format!("{} player(s) moved to the new server", st.players) } else { "empty map".to_string() }
        } else {
            match t.save_if_players(c)? {
                SaveOutcome::Empty => "empty map".to_string(),
                SaveOutcome::Saved { players, ms, reply } => {
                    println!("[promote] {}: saved world ({players} player(s) online) in {ms} ms ({reply})", t.label);
                    format!("saved world ({players} on, {ms}ms)")
                }
            }
        };
        if t.tm.is_none() {
            seed_map_libraries(c, &t.key)?;
        }
        let map_dir = &t.map_dir;
        let swap_t0 = Instant::now();
        let pid_before = t.pid(c);
        let mut active_log = wait::resolve_active_log_path(&t.log_path, pid_before);
        let mut log_off = std::fs::metadata(&active_log).map(|m| m.len()).unwrap_or(0);
        let arkfix_before = read_json_file(&map_dir.join(ARKFIX_LOADED_JSON));
        let livemods_before = read_json_file(&map_dir.join(LIVEMODS_LOADED_JSON));
        let from_arkfix = arkfix_before.as_ref().and_then(|v| v["sha256"].as_str()).map(|s| short_hash(s).to_string());
        let from_livemods = livemods_before.as_ref().and_then(|v| v["sha256"].as_str()).map(|s| short_hash(s).to_string());
        let to_arkfix = needed.iter().find(|ch| ch.kind == "arkfix").map(|ch| short_hash(&ch.hash).to_string());
        let to_livemods = needed.iter().find(|ch| ch.kind == "livemods").map(|ch| short_hash(&ch.hash).to_string());
        let host_hotswap = target_supports_hotswap(map_dir, pid_before);
        let has_arkfix = needed.iter().any(|ch| ch.kind == "arkfix");
        let library = needed.iter().any(|ch| ch.is_library());
        let what = needed.iter().map(|ch| ch.what.as_str()).collect::<Vec<_>>().join(" + ");
        let primary = needed.iter().find(|ch| ch.kind == "arkfix").or(needed.first()).copied().ok_or("nothing to apply")?;
        let mut fell_back = false;

        snapshot_known_good(&t.gate_dir, map_dir, &t.key, &c.mods.clone(), false)?;
        write_pending_change(
            map_dir,
            &PendingChange {
                ts: now_unix(),
                kind: primary.kind.clone(),
                what: what.clone(),
                hash: primary.hash.clone(),
                mod_id: primary.mod_id.clone(),
                by: o.by.clone(),
                prev_good_dir: good_dir(&t.gate_dir, &t.key).display().to_string(),
                hot_swapped: has_arkfix && st.mode == ApplyMode::InPlace,
                also: needed
                    .iter()
                    .filter(|ch| ch.hash != primary.hash)
                    .map(|ch| ChangePart { kind: ch.kind.clone(), hash: ch.hash.clone(), mod_id: ch.mod_id.clone() })
                    .collect(),
            },
        )?;

        let mut failure: Option<Failure> = None;
        let restarted = st.mode == ApplyMode::Handover;
        if restarted && has_arkfix && !host_hotswap {
            fell_back = true;
        }
        if restarted {
            if has_players && !o.allow_handover {
                return Err(format!(
                    "PROMOTE REFUSED on {}: {} player(s) online and host cannot hot-swap in place (handover disabled during live shipping; pass --allow-handover only for explicit maintenance)",
                    t.label, st.players
                ));
            }
            for ch in &needed {
                apply_change_files(c, t, ch)?;
            }
            hand_over_or_restore(c, t)?;
            active_log = wait::resolve_active_log_path(&t.log_path, t.pid(c));
            log_off = std::fs::metadata(&active_log).map(|m| m.len()).unwrap_or(0);
            println!("[promote] {}: handed over to a new server on the new files (hot-swappable from now on)", t.label);
        } else {
            // Write every changing file together first so `livemods` and `arkfix` hot-swap in a
            // single game tick instead of serializing two round-trips across separate frames.
            for ch in &needed {
                apply_change_files(c, t, ch)?;
            }
            if host_hotswap {
                // Best-effort quick RCON poke wakes 3 Hz idle / zswap-compressed maps promptly.
                let _ = t.rcon(c, "ListPlayers", Duration::from_millis(250));
                let specs: Vec<ReceiptWaitSpec<'_>> = needed
                    .iter()
                    .filter(|ch| ch.is_library())
                    .map(|ch| ReceiptWaitSpec {
                        kind: ch.kind.as_str(),
                        receipt_file: ch.receipt_file(),
                        hash: ch.hash.as_str(),
                        prev: if ch.kind == "arkfix" { arkfix_before.as_ref() } else { livemods_before.as_ref() },
                    })
                    .collect();
                match wait_hotswap_receipts_live(map_dir, &specs, pid_before, HOTSWAP_RECEIPT_TIMEOUT, || {
                    t.active(c) && pid_before.is_none_or(|b| t.pid(c).is_none_or(|a| a == b))
                }) {
                    Ok(done) => {
                        for (kind, new_gen, ms) in done {
                            if let Some(ch) = needed.iter().find(|ch| ch.kind == kind) {
                                println!(
                                    "[promote] {}: {} {} live in gen {new_gen} after {ms} ms (0 restart)",
                                    t.label,
                                    ch.kind,
                                    short_hash(&ch.hash)
                                );
                            }
                        }
                    }
                    Err((why, block)) => {
                        failure = Some(Failure { why, block });
                    }
                }
            }
        }

        let wait_s = if is_canary { o.soak_secs.max(1) } else if host_hotswap { 0 } else { 1 };
        let deadline = Instant::now() + Duration::from_secs(wait_s);
        let fail = |why: String| Some(Failure { why, block: true });
        if failure.is_none() && is_canary && library {
            let wt = match &t.tm {
                Some(tm) => wait::target_from_testmap(c, tm),
                None => wait::target_from_cluster_map(c, &t.key)?,
            };
            let win_s = o.window.unwrap_or_else(canary_window_secs);
            println!("[promote] {}: canary triggers SaveWorld + {win_s} s live check (passive {} s supervisor rollback active)", t.label, crash_window_secs());
            if let Err(e) = wait::watch_canary(&wt, Duration::from_secs(win_s), Duration::from_secs(CANARY_AUTOSAVE_LIMIT_SECS), true) {
                failure = fail(e);
            }
        }
        let log_watch = active_log.parent().and_then(DirWatch::open);
        while failure.is_none() && Instant::now() < deadline {
            if !t.active(c) {
                failure = fail(read_tail_crash_reason(&active_log));
                break;
            }
            if !restarted {
                if let (Some(b), Some(a)) = (pid_before, t.pid(c)) {
                    if a != b {
                        failure = fail(format!("server process restarted during rollout ({b} -> {a})"));
                        break;
                    }
                }
            }
            let fatals = find_fatal_log_lines(&read_log_from(&active_log, log_off));
            if !fatals.is_empty() {
                failure = fail(fatals.into_iter().take(2).collect::<Vec<_>>().join(" | "));
                break;
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            if let Some(ref w) = log_watch {
                let _ = w.poll_names(rem.min(Duration::from_millis(250)));
            } else {
                std::thread::sleep(rem.min(Duration::from_millis(100)));
            }
        }
        if failure.is_none() && host_hotswap && library && !restarted {
            match ping_arkfix(map_dir, HOTSWAP_PING_TIMEOUT) {
                Some(ping) => {
                    if let Some(ch) = needed.iter().find(|ch| ch.is_library() && ping[ch.ping_key()].as_str() != Some(ch.hash.as_str())) {
                        failure = fail(format!("active {} hash mismatch after hot-swap", ch.kind));
                    }
                }
                None => failure = fail("server game thread did not answer arkfix-ping after hot-swap".into()),
            }
        }
        // Catch supervisor rollbacks that restarted the server on known-good before we checked.
        if failure.is_none() {
            failure = rolled_back_since(map_dir, started).map(|w| Failure { why: format!("crashed and was rolled back by its supervisor: {w}"), block: true });
        }
        // RCON last with retries so a page-in or autosave never triggers a false rollback.
        if failure.is_none() {
            if let Err(e) = retry_rcon(RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, std::thread::sleep, |_| t.players(c)) {
                failure = fail(format!("RCON stopped answering after live change: {e}"));
            }
        }

        if let Some(Failure { why, block }) = failure {
            if block {
                for ch in &needed {
                    let _ = block_artifact(&t.gate_dir, &ch.kind, &ch.hash, &t.key, &why, wait_s);
                }
            }
            if read_pending_change(map_dir).is_some() {
                let active_now = t.active(c);
                let pid_now = t.pid(c);
                let host_now = active_now && target_supports_hotswap(map_dir, pid_now);
                let arkfix_now = read_json_file(&map_dir.join(ARKFIX_LOADED_JSON));
                let restored = restore_known_good(&t.gate_dir, map_dir, &t.key).ok();
                if t.tm.is_some() {
                    let good = good_dir(&t.gate_dir, &t.key);
                    if good.join("liblivemods.so").exists() {
                        let _ = atomic_copy(&good.join("liblivemods.so"), &t.livemods_dst);
                    }
                    if good.join("libarkfix.so").exists() {
                        let _ = atomic_copy(&good.join("libarkfix.so"), &t.arkfix_dst);
                    }
                }
                clear_pending_change(map_dir);
                if has_arkfix {
                    let restored_hash = restored.as_ref().map(|m| m.arkfix_hash.as_str()).unwrap_or("");
                    match rollback_arkfix_live(
                        map_dir,
                        &t.arkfix_dst,
                        restored_hash,
                        active_now,
                        host_now,
                        pid_now,
                        arkfix_now.as_ref(),
                        HOTSWAP_RECEIPT_TIMEOUT,
                        HOTSWAP_PING_TIMEOUT,
                        || t.active(c) && pid_now.is_none_or(|b| t.pid(c).is_none_or(|a| a == b)),
                    ) {
                        LiveRollbackOutcome::StillActive => {
                            println!(
                                "[promote] {}: confirmed known-good arkfix ({}) is still active (0 restart)",
                                t.label,
                                short_hash(restored_hash)
                            );
                        }
                        LiveRollbackOutcome::SwappedBack { generation, ms } => {
                            println!(
                                "[promote] {}: hot-swapped back to known-good arkfix ({}, gen {generation}) in {ms} ms (0 restart)",
                                t.label,
                                short_hash(restored_hash)
                            );
                        }
                        LiveRollbackOutcome::NeedsRestart { restored_hotswap, reason } => {
                            fell_back = true;
                            println!("[promote] {}: {reason}; restarting cleanly", t.label);
                            let _ = restart_promote_target(c, t);
                            if !restored_hotswap {
                                let _ = std::fs::remove_file(map_dir.join(ARKFIX_LOADED_JSON));
                            }
                        }
                    }
                }
            }
            let (tag, note) = if block {
                ("rolled_back_and_blocked", "rolled back & blocked")
            } else {
                ("rolled_back", "rolled back, not blocked (retry once the map is healthy)")
            };
            let log_tail = read_log_from(&active_log, log_off);
            let players_after = t.players(c).ok().map(|n| n as u32);
            let players_before = Some(st.players as u32);
            let drops = players_after.map(|a| (st.players as u32).saturating_sub(a));
            if library {
                append_swap_record(
                    &t.gate_dir,
                    &SwapRecord {
                        ts: crate::util::stamp(),
                        ts_unix: now_unix(),
                        actor: o.by.clone(),
                        map: t.label.clone(),
                        source: if t.tm.is_some() { "testmap" } else { "live" }.into(),
                        mode: if restarted { "handover" } else if fell_back { "restart" } else { "hotswap" }.into(),
                        from_arkfix: from_arkfix.clone(),
                        to_arkfix: to_arkfix.clone(),
                        from_livemods: from_livemods.clone(),
                        to_livemods: to_livemods.clone(),
                        duration_ms: swap_t0.elapsed().as_millis() as u64,
                        players_before,
                        players_after,
                        drops,
                        worst_gap_ms: parse_worst_frame_gap_ms(&log_tail),
                        errors: vec![why.clone()],
                        fell_back,
                        rolled_back: true,
                        ok: false,
                        detail: save_note.clone(),
                    },
                );
            }
            for ch in &needed {
                t.record(c, &o.by, &ch.kind, &ch.what, &ch.hash, tag, &why);
            }
            return Err(format!(
                "PROMOTE HALTED on {} ({}): {why} — {note}: {}. Maps with players untouched.",
                t.label,
                if is_canary { "CANARY" } else { "map" },
                needed.iter().map(|ch| short_hash(&ch.hash)).collect::<Vec<_>>().join(" + ")
            ));
        }

        let res_tag = if is_canary { "canary_ok" } else if has_players { "saved_and_applied" } else { "applied" };
        if library {
            let log_tail = read_log_from(&active_log, log_off);
            let players_after = t.players(c).ok().map(|n| n as u32);
            let players_before = Some(st.players as u32);
            let drops = players_after.map(|a| (st.players as u32).saturating_sub(a));
            append_swap_record(
                &t.gate_dir,
                &SwapRecord {
                    ts: crate::util::stamp(),
                    ts_unix: now_unix(),
                    actor: o.by.clone(),
                    map: t.label.clone(),
                    source: if t.tm.is_some() { "testmap" } else { "live" }.into(),
                    mode: if restarted { "handover" } else { "hotswap" }.into(),
                    from_arkfix,
                    to_arkfix,
                    from_livemods,
                    to_livemods,
                    duration_ms: swap_t0.elapsed().as_millis() as u64,
                    players_before,
                    players_after,
                    drops,
                    worst_gap_ms: parse_worst_frame_gap_ms(&log_tail),
                    errors: vec![],
                    fell_back,
                    rolled_back: false,
                    ok: true,
                    detail: save_note.clone(),
                },
            );
        }
        for ch in &needed {
            t.record(c, &o.by, &ch.kind, &ch.what, &ch.hash, res_tag, &save_note);
        }
        println!("[promote] {}: {res_tag} ({save_note})", t.label);
        Ok(())
    };

    let mut applied = 0usize;
    for label in &plan.canaries {
        apply_target(label, true)?;
        applied += 1;
    }
    let t_canary = t_start.elapsed().as_millis() as u64;

    let results: Vec<Result<(), String>> = std::thread::scope(|s| {
        let apply_target = &apply_target;
        let in_place: Vec<_> = plan.in_place.iter().map(|l| s.spawn(move || apply_target(l, false))).collect();
        let handovers = run_bounded(&plan.handover, HANDOVER_CONCURRENCY, |l| apply_target(l, false));
        in_place.into_iter().map(|h| h.join().unwrap()).chain(handovers).collect()
    });
    let mut first_err: Option<String> = None;
    for r in results {
        match r {
            Ok(()) => applied += 1,
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    let total = t_start.elapsed().as_millis() as u64;
    println!("[promote] timing: plan={t_plan}ms canary={}ms rollout={}ms total={total}ms", t_canary - t_plan, total - t_canary);
    if let Some(e) = first_err {
        return Err(e);
    }
    if o.testmap.is_none() && o.maps_spec.as_deref().is_none_or(|m| m == "all") {
        for ch in changes.iter().filter(|ch| ch.is_library()) {
            let _ = atomic_copy(Path::new(&ch.artifact), &c.ark_dir.join("bin").join(format!("lib{}.so", ch.kind)));
        }
    }
    println!(
        "[promote] complete: {} applied on {applied} map(s), {} already current",
        changes.iter().map(|ch| format!("{} {}", ch.kind, short_hash(&ch.hash))).collect::<Vec<_>>().join(" + "),
        plan.current.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_contracts::paths::{ARKFIX_PING_REQ, ARKFIX_PING_RES};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let d = std::env::temp_dir().join(format!("ark-promote-{tag}-{}-{ns}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn wait_hotswap_receipts_live_confirms_both_libraries_in_one_pass_and_fails_fast_on_exit() {
        let dir = tmp_dir("dual");
        let prev_lm = json!({"pid": 42, "sha256": "old_lm", "gen": 1, "ok": true});
        let prev_af = json!({"pid": 42, "sha256": "old_af", "gen": 1, "ok": true});
        let specs = [
            ReceiptWaitSpec { kind: "livemods", receipt_file: LIVEMODS_LOADED_JSON, hash: "new_lm", prev: Some(&prev_lm) },
            ReceiptWaitSpec { kind: "arkfix", receipt_file: ARKFIX_LOADED_JSON, hash: "new_af", prev: Some(&prev_af) },
        ];

        let d2 = dir.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            atomic_write(&d2.join(LIVEMODS_LOADED_JSON), r#"{"pid":42,"sha256":"new_lm","gen":2,"ok":true}"#).unwrap();
            atomic_write(&d2.join(ARKFIX_LOADED_JSON), r#"{"pid":42,"sha256":"new_af","gen":2,"ok":true}"#).unwrap();
        });
        let done = wait_hotswap_receipts_live(&dir, &specs, Some(42), Duration::from_secs(2), || true).unwrap();
        writer.join().unwrap();
        assert_eq!(done.len(), 2);
        assert_eq!(done[0].0, "livemods");
        assert_eq!(done[0].1, 2);
        assert_eq!(done[1].0, "arkfix");
        assert_eq!(done[1].1, 2);

        // Process exit must abort immediately instead of waiting for the full 25 s ceiling.
        let t0 = Instant::now();
        let (why, block) = wait_hotswap_receipts_live(&dir, &specs, Some(99), Duration::from_secs(25), || false).unwrap_err();
        assert!(block && why.contains("exited"), "{why}");
        assert!(t0.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rollback_arkfix_live_avoids_restart_when_restored_so_supports_hotswap() {
        let dir = tmp_dir("rb-live");
        let so = dir.join("libarkfix.so");
        std::fs::write(&so, b"\x7fELF\0arkfix_host_v1\0arkfix_activate_v1\0arkfix_deactivate_v1\0").unwrap();
        let good_hash = "f54de459d89e";

        // Case 1: promote timed out before swapping; ping confirms good_hash is still active -> 0 restart.
        let stop = Arc::new(AtomicBool::new(false));
        let stop1 = Arc::clone(&stop);
        let d1 = dir.clone();
        let responder = std::thread::spawn(move || {
            while !stop1.load(Ordering::Relaxed) {
                let req = d1.join(ARKFIX_PING_REQ);
                if req.exists() {
                    let _ = std::fs::remove_file(&req);
                    let body = format!(r#"{{"ticks":10,"pid":42,"arkfix_gen":1,"arkfix_sha256":"{good_hash}"}}"#);
                    let _ = atomic_write(&d1.join(ARKFIX_PING_RES), &body);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let out = rollback_arkfix_live(
            &dir,
            &so,
            good_hash,
            true,
            true,
            Some(42),
            None,
            Duration::from_secs(2),
            Duration::from_secs(2),
            || true,
        );
        stop.store(true, Ordering::Relaxed);
        responder.join().unwrap();
        assert_eq!(out, LiveRollbackOutcome::StillActive);

        // Case 2: server had swapped to bad_hash, then swaps back to good_hash -> SwappedBack (0 restart).
        let prev = json!({"pid": 42, "sha256": "bad_hash", "gen": 2, "ok": true});
        let stop2 = Arc::new(AtomicBool::new(false));
        let stop2c = Arc::clone(&stop2);
        let d2 = dir.clone();
        let responder2 = std::thread::spawn(move || {
            let mut pings = 0usize;
            while !stop2c.load(Ordering::Relaxed) {
                let req = d2.join(ARKFIX_PING_REQ);
                if req.exists() {
                    let _ = std::fs::remove_file(&req);
                    pings += 1;
                    let sha = if pings == 1 { "bad_hash" } else { good_hash };
                    let body = format!(r#"{{"ticks":{},"pid":42,"arkfix_gen":{},"arkfix_sha256":"{sha}"}}"#, 10 + pings, if pings == 1 { 2 } else { 3 });
                    let _ = atomic_write(&d2.join(ARKFIX_PING_RES), &body);
                    if pings == 1 {
                        let rec = format!(r#"{{"pid":42,"sha256":"{good_hash}","gen":3,"ok":true}}"#);
                        let _ = atomic_write(&d2.join(ARKFIX_LOADED_JSON), &rec);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let out2 = rollback_arkfix_live(
            &dir,
            &so,
            good_hash,
            true,
            true,
            Some(42),
            Some(&prev),
            Duration::from_secs(2),
            Duration::from_secs(2),
            || true,
        );
        stop2.store(true, Ordering::Relaxed);
        responder2.join().unwrap();
        assert!(matches!(out2, LiveRollbackOutcome::SwappedBack { generation: 3, .. }), "{out2:?}");

        // Case 3: pre-hotswap restored .so genuinely cannot hot-swap in place -> NeedsRestart.
        std::fs::write(&so, b"\x7fELF\0arkfix_enabled\0").unwrap();
        let out3 = rollback_arkfix_live(
            &dir,
            &so,
            good_hash,
            true,
            true,
            Some(42),
            Some(&prev),
            Duration::from_millis(50),
            Duration::from_millis(50),
            || true,
        );
        assert!(matches!(out3, LiveRollbackOutcome::NeedsRestart { restored_hotswap: false, .. }), "{out3:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
