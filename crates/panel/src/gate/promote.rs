//! `ark promote`: canary-first rollout (in-place hot-swap or handover) with auto-rollback on failure.
use super::plan::{
    ApplyMode, HANDOVER_CONCURRENCY, RCON_CHECK_ATTEMPTS, RCON_CHECK_GAP, RolloutPlan, TargetState,
    library_is_current, plan_apply_mode, plan_rollout, retry_rcon, run_bounded,
};
use super::rollback::{arkfix_so_supports_hotswap, rolled_back_since, try_hotswap_restored_arkfix};
use super::store::{
    ChangePart, LiveChangeEntry, PendingChange, SaveOutcome, append_live_change, atomic_copy,
    block_artifact, canary_window_secs, check_blocked, check_pass, clear_pending_change,
    crash_window_secs, default_actor, find_fatal_log_lines, map_pid_sync, ping_arkfix,
    read_log_from, read_pass, read_pending_change, read_tail_crash_reason, restore_known_good,
    save_world_and_wait_sync, seed_map_libraries, snapshot_known_good, target_supports_hotswap,
    testmap_pid_sync, unit_active_sync, wait_hotswap_receipt, write_pending_change,
};
use crate::config::{self, Config};
use crate::testmap;
use crate::util::{now_unix, read_json_file, stamp};
use crate::wait::{self, DirWatch};
use ark_contracts::gate::pass_is_per_build;
use ark_contracts::kv::atomic_write;
use ark_contracts::paths::{
    ARKFIX_LOADED_JSON, FAST_SPAWNS_MODE, LIVE_MODS_TXT, LIVEMODS_LOADED_JSON, good_dir,
    staging_dir,
};
use ark_contracts::sha256::{
    hash_mod, hash_spawns_mode, normalize_spawns_mode, sha256_file as hash_file, short_hash,
};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CANARY_AUTOSAVE_LIMIT_SECS: u64 = 90;

const PROMOTE_USAGE: &str = "usage:
  ark promote all [--livemods <so>] [--arkfix <so>] [--maps <m1,m2>|all] [--canary <empty-map>] [--empty-only] [--dry-run [--json]] [--by <who>]
      both libraries (default /srv/ark/gate/staging/), only on maps not already running them: one canary, then every other map at once
  ark promote <livemods|arkfix|mod|spawns> <artifact> [--maps <m1,m2>|all] [--canary <empty-map>] [--soak <secs>] [--window <secs>] [--empty-only] [--dry-run] [--by <who>]
  ark promote <kind> <artifact> | all --testmap <prod-gate testmap> [--soak <secs>] [--window <secs>]   (proof on a stand-in live map)";

struct PromoteTarget {
    key: String,
    label: String,
    map_dir: PathBuf,
    gate_dir: PathBuf,
    log_path: PathBuf,
    livemods_dst: PathBuf,
    arkfix_dst: PathBuf,
    tm: Option<testmap::TestMapEntry>,
}

impl PromoteTarget {
    fn cluster(c: &Config, map: &str) -> Self {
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

    fn testmap(c: &Config, tm: testmap::TestMapEntry) -> Self {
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

    fn active(&self, c: &Config) -> bool {
        match &self.tm {
            Some(tm) => testmap::is_unit_running_state(&testmap::user_unit_state(&tm.unit)),
            None => unit_active_sync(&c.unit(&self.key)),
        }
    }

    fn pid(&self, c: &Config) -> Option<u32> {
        let from_file = std::fs::read_to_string(self.map_dir.join("child.pid"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|p| Path::new(&format!("/proc/{p}")).exists());
        match &self.tm {
            Some(tm) => from_file.or_else(|| testmap_pid_sync(&tm.unit)),
            None => from_file.or_else(|| map_pid_sync(c, &self.key)),
        }
    }

    fn rcon(&self, c: &Config, cmd: &str, timeout: Duration) -> Result<String, String> {
        match &self.tm {
            Some(tm) => arkrcon::command_at("127.0.0.1", tm.rcon_port, &tm.admin_password, cmd, timeout),
            None => {
                let info = c.map_info(&self.key).ok_or_else(|| format!("unknown cluster map '{}'", self.key))?;
                let (_, _, rcon_port) = config::ports(&c.game, info.index);
                arkrcon::command_at("127.0.0.1", rcon_port, &c.game.admin_password, cmd, timeout)
            }
        }
    }

    fn players(&self, c: &Config) -> Result<usize, String> {
        self.rcon(c, "ListPlayers", Duration::from_secs(5)).map(|r| arkrcon::parse_players(&r).len())
    }

    fn save_if_players(&self, c: &Config) -> Result<SaveOutcome, String> {
        if self.tm.is_none() {
            return save_world_and_wait_sync(c, &self.key);
        }
        let players = self.players(c)?;
        if players == 0 {
            return Ok(SaveOutcome::Empty);
        }
        let t0 = Instant::now();
        let reply = self
            .rcon(c, "SaveWorld", Duration::from_secs(45))
            .map_err(|e| format!("SaveWorld failed on {} with {players} player(s) online: {e}", self.label))?;
        Ok(SaveOutcome::Saved { players, ms: t0.elapsed().as_millis() as u64, reply: reply.trim().to_string() })
    }

    fn record(&self, c: &Config, by: &str, kind: &str, what: &str, hash: &str, result: &str, detail: &str) {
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
    empty_only: bool,
    dry_run: bool,
    json: bool,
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
            (flag @ ("--empty-only" | "--dry-run" | "--json"), _) => {
                match flag {
                    "--empty-only" => o.empty_only = true,
                    "--dry-run" => o.dry_run = true,
                    _ => o.json = true,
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

fn promote_targets(c: &Config, o: &PromoteOpts) -> Result<Vec<PromoteTarget>, String> {
    let targets: Vec<PromoteTarget> = if let Some(name) = &o.testmap {
        if o.maps_spec.is_some() || o.canary.is_some() {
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
        let names: Vec<String> = match o.maps_spec.as_deref() {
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

fn hand_over_or_restore(c: &Config, t: &PromoteTarget) -> Result<(), String> {
    let ark = c.ark_dir.join("bin/ark");
    let run = |args: &[&str]| Command::new(&ark).args(args).stdin(Stdio::null()).status().is_ok_and(|s| s.success());
    if run(&["restart", &t.key]) && run(&["wait", &t.key, "ready"]) {
        return Ok(());
    }
    let _ = restore_known_good(&t.gate_dir, &t.map_dir, &t.key);
    clear_pending_change(&t.map_dir);
    let _ = run(&["restart", &t.key]);
    Err(format!("PROMOTE HALTED on {}: the server did not come back on the new files; restored known-good", t.label))
}

fn restart_promote_target(c: &Config, t: &PromoteTarget) -> Result<(), String> {
    if let Some(ref tm) = t.tm {
        let st = Command::new("systemctl")
            .args(["--user", "restart", &tm.unit])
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
}

fn run_promote(c: &Config, mut changes: Vec<Change>, o: &PromoteOpts) -> Result<(), String> {
    let t_start = Instant::now();
    changes.sort_by_key(Change::order);
    let targets = promote_targets(c, o)?;
    let new_arkfix_hotswap = changes.iter().find(|ch| ch.kind == "arkfix").is_none_or(|ch| arkfix_so_supports_hotswap(Path::new(&ch.artifact)));

    let states: Vec<TargetState> = std::thread::scope(|s| {
        let handles: Vec<_> = targets
            .iter()
            .map(|t| {
                let changes = &changes;
                s.spawn(move || {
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
                    let players = if needed.is_empty() { 0 } else { t.players(c).unwrap_or(0) };
                    TargetState { label: t.label.clone(), players, needed, mode }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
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
    let plan = plan_rollout(&states, explicit, o.testmap.is_none());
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
    let apply_target = |label: &str, is_canary: bool| -> Result<Option<String>, String> {
        let (t, st) = targets.iter().zip(&states).find(|(t, _)| t.label == label).ok_or_else(|| format!("no target {label}"))?;
        let needed: Vec<&Change> = changes.iter().filter(|ch| st.needed.contains(&ch.kind)).collect();
        let has_players = st.players > 0;
        if let Some((m, why)) = targets.iter().find_map(|x| rolled_back_since(&x.map_dir, started).map(|w| (x.label.clone(), w))) {
            return Err(format!("PROMOTE HALTED before {}: {m} rolled back during this rollout ({why})", t.label));
        }
        let save_note = if o.empty_only {
            if t.players(c).map_or(true, |n| n > 0) {
                println!("[promote] {}: skipped, players on (--empty-only); promote it again once empty", t.label);
                return Ok(Some(t.label.clone()));
            }
            "empty map".to_string()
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
        let pid_before = t.pid(c);
        let mut active_log = wait::resolve_active_log_path(&t.log_path, pid_before);
        let mut log_off = std::fs::metadata(&active_log).map(|m| m.len()).unwrap_or(0);
        let arkfix_before = read_json_file(&map_dir.join(ARKFIX_LOADED_JSON));
        let livemods_before = read_json_file(&map_dir.join(LIVEMODS_LOADED_JSON));
        let host_hotswap = target_supports_hotswap(map_dir, pid_before);
        let has_arkfix = needed.iter().any(|ch| ch.kind == "arkfix");
        let library = needed.iter().any(|ch| ch.is_library());
        let what = needed.iter().map(|ch| ch.what.as_str()).collect::<Vec<_>>().join(" + ");
        let primary = needed.iter().find(|ch| ch.kind == "arkfix").or(needed.first()).copied().ok_or("nothing to apply")?;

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
        if restarted {
            for ch in &needed {
                apply_change_files(c, t, ch)?;
            }
            hand_over_or_restore(c, t)?;
            active_log = wait::resolve_active_log_path(&t.log_path, t.pid(c));
            log_off = std::fs::metadata(&active_log).map(|m| m.len()).unwrap_or(0);
            println!("[promote] {}: handed over to a new server on the new files (hot-swappable from now on)", t.label);
        } else {
            for ch in &needed {
                apply_change_files(c, t, ch)?;
                if !(ch.is_library() && host_hotswap) {
                    continue;
                }
                let before = if ch.kind == "arkfix" { arkfix_before.as_ref() } else { livemods_before.as_ref() };
                match wait_hotswap_receipt(map_dir, ch.receipt_file(), &ch.hash, pid_before, before, Duration::from_secs(8)) {
                    Ok((new_gen, ms)) => println!("[promote] {}: {} {} live in gen {new_gen} after {ms} ms (0 restart)", t.label, ch.kind, short_hash(&ch.hash)),
                    Err(e) => {
                        let block = !e.starts_with("timed out");
                        failure = Some(Failure { why: e, block });
                        break;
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
            match ping_arkfix(map_dir, Duration::from_secs(3)) {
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
                    let (rolled_back_live, restored_hotswap) = try_hotswap_restored_arkfix(
                        map_dir,
                        &t.arkfix_dst,
                        restored_hash,
                        active_now,
                        true,
                        host_now,
                        pid_now,
                        arkfix_now.as_ref(),
                        &t.label,
                    );
                    if !rolled_back_live {
                        println!("[promote] {}: restored libarkfix.so ({}) cannot hot-swap in place; restarting cleanly", t.label, short_hash(restored_hash));
                        let _ = restart_promote_target(c, t);
                        if !restored_hotswap {
                            let _ = std::fs::remove_file(map_dir.join(ARKFIX_LOADED_JSON));
                        }
                    }
                }
            }
            let (tag, note) = if block {
                ("rolled_back_and_blocked", "rolled back & blocked")
            } else {
                ("rolled_back", "rolled back, not blocked (retry once the map is healthy)")
            };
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
        for ch in &needed {
            t.record(c, &o.by, &ch.kind, &ch.what, &ch.hash, res_tag, &save_note);
        }
        println!("[promote] {}: {res_tag} ({save_note})", t.label);
        Ok(None)
    };

    let mut applied = 0usize;
    for label in &plan.canaries {
        if let Some(s) = apply_target(label, true)? {
            return Err(format!("PROMOTE HALTED: canary {s} got players before its change (--empty-only); nothing else was touched"));
        }
        applied += 1;
    }
    let t_canary = t_start.elapsed().as_millis() as u64;

    let results: Vec<Result<Option<String>, String>> = std::thread::scope(|s| {
        let apply_target = &apply_target;
        let in_place: Vec<_> = plan.in_place.iter().map(|l| s.spawn(move || apply_target(l, false))).collect();
        let handovers = run_bounded(&plan.handover, HANDOVER_CONCURRENCY, |l| apply_target(l, false));
        in_place.into_iter().map(|h| h.join().unwrap()).chain(handovers).collect()
    });
    let mut skipped: Vec<String> = Vec::new();
    let mut first_err: Option<String> = None;
    for r in results {
        match r {
            Ok(Some(label)) => skipped.push(label),
            Ok(None) => applied += 1,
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
    if !skipped.is_empty() {
        println!("[promote] complete on {applied} map(s); waiting for players to leave: {}", skipped.join(", "));
        return Ok(());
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
