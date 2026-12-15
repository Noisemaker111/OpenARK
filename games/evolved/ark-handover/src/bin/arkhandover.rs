//! CLI entry point for `arkhandover` (`games/evolved/ark-handover`).
//!
//! Subcommands:
//! - `node`: runs a live handover-capable native ASE server node (active or standby gate).
//! - `soak`: runs a multi-round live `ark-server <-> ark-server` port-swap + save-handoff soak
//!   with zero-loss census verification and mid-soak injected-fault fail-closed rollback proof.
//! - `parity-probe`: runs the Stage-105 World-Parity Probe against a real `.ark` v9 save and
//!   emits JSONL compatible with `tools/parity/diff.ts`.
//! - `verify-diff`: compares two `.ark` v9 saves (+ sibling `.arkprofile`/`.arktribe` dirs) via
//!   `ark-save` structural diff and entity census.

use ark_handover::atomic_write_str;
use ark_handover::gate::WireFormat;
use ark_handover::handoff::{FaultInjection, HandoffPolicy, verify_handoff_files};
use ark_handover::node::{NodeConfig, run_node};
use ark_handover::parity_probe::{ProbeConfig, run_world_parity_probe};
use ark_handover::soak::{SoakConfig, run_live_soak};
use ark_world::World;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(sub) = args.first().map(String::as_str) else {
        print_usage();
        return ExitCode::from(2);
    };

    let res = match sub {
        "-h" | "--help" | "help" => {
            print_usage();
            return ExitCode::SUCCESS;
        }
        "node" => cmd_node(&args[1..]),
        "soak" => cmd_soak(&args[1..]),
        "parity-probe" => cmd_parity_probe(&args[1..]),
        "verify-diff" => cmd_verify_diff(&args[1..]),
        other => Err(format!("unknown subcommand '{other}'")),
    };

    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("arkhandover error: {e}");
            ExitCode::from(1)
        }
    }
}

fn print_usage() {
    println!(
        "Usage: arkhandover <subcommand> [options]\n\
         \n\
         Subcommands:\n\
           node          Run a live handover-capable native ASE server node (active or --standby-dir)\n\
           soak          Run N-round live port-swap + save-handoff soak + fault-injection rollback proof\n\
           parity-probe  Run Stage-105 World-Parity Probe on a .ark v9 save (emits tools/parity/diff.ts JSONL)\n\
           verify-diff   Verify zero-loss structural diff + profile/tribe integrity between two saves"
    );
}

fn cmd_node(args: &[String]) -> Result<(), String> {
    let mut cfg = NodeConfig::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--map" => cfg.map_name = take_arg(args, &mut i, "--map")?,
            "--bind" => cfg.bind_ip = take_arg(args, &mut i, "--bind")?,
            "--port" => cfg.port = parse_num(&take_arg(args, &mut i, "--port")?, "--port")?,
            "--query-port" => {
                cfg.query_port = parse_num(&take_arg(args, &mut i, "--query-port")?, "--query-port")?
            }
            "--rcon-port" => {
                cfg.rcon_port = parse_num(&take_arg(args, &mut i, "--rcon-port")?, "--rcon-port")?
            }
            "--rcon-password" => cfg.rcon_password = take_arg(args, &mut i, "--rcon-password")?,
            "--steam-id" => {
                cfg.steam_id = parse_num(&take_arg(args, &mut i, "--steam-id")?, "--steam-id")?
            }
            "--active-mods" => {
                cfg.active_mods = parse_csv_u64(&take_arg(args, &mut i, "--active-mods")?)?
            }
            "--content-dir" => {
                cfg.content_dir = Some(PathBuf::from(take_arg(args, &mut i, "--content-dir")?))
            }
            "--config-dir" => {
                cfg.config_dir = Some(PathBuf::from(take_arg(args, &mut i, "--config-dir")?))
            }
            "--save-file" => {
                cfg.save_file = Some(PathBuf::from(take_arg(args, &mut i, "--save-file")?))
            }
            "--save-dir" => {
                cfg.save_dir = Some(PathBuf::from(take_arg(args, &mut i, "--save-dir")?))
            }
            "--save-out" => {
                cfg.save_out = Some(PathBuf::from(take_arg(args, &mut i, "--save-out")?))
            }
            "--control-dir" => {
                cfg.control_dir = Some(PathBuf::from(take_arg(args, &mut i, "--control-dir")?))
            }
            "--standby-dir" => {
                cfg.standby_dir = Some(PathBuf::from(take_arg(args, &mut i, "--standby-dir")?))
            }
            "--panel-kv" => cfg.wire_format = WireFormat::PanelKv,
            "--max-idle-secs" => {
                cfg.max_idle_secs =
                    parse_num(&take_arg(args, &mut i, "--max-idle-secs")?, "--max-idle-secs")?
            }
            other => return Err(format!("unknown node flag '{other}'")),
        }
        i += 1;
    }
    run_node(cfg)
}

fn cmd_soak(args: &[String]) -> Result<(), String> {
    let self_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut rounds = 10usize;
    let mut map_name = "TheIsland".to_string();
    let mut save_file: Option<PathBuf> = None;
    let mut save_dir: Option<PathBuf> = None;
    let mut content_dir: Option<PathBuf> = None;
    let mut config_dir: Option<PathBuf> = None;
    let mut active_mods: Vec<u64> = Vec::new();
    let mut work_dir = std::env::temp_dir().join(format!("ark-handover-soak-{}", std::process::id()));
    let mut bind_ip = "127.0.0.1".to_string();
    let mut port = 0u16;
    let mut query_port = 0u16;
    let mut rcon_port = 0u16;
    let mut rcon_password = "openark-handover-rcon".to_string();
    let mut inject_fault_after: Option<usize> = None;
    let mut no_fault = false;
    let mut fault_kind = FaultInjection::DropDino;
    let mut report_out: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--rounds" => rounds = parse_num(&take_arg(args, &mut i, "--rounds")?, "--rounds")?,
            "--map" => map_name = take_arg(args, &mut i, "--map")?,
            "--save-file" => save_file = Some(PathBuf::from(take_arg(args, &mut i, "--save-file")?)),
            "--save-dir" => save_dir = Some(PathBuf::from(take_arg(args, &mut i, "--save-dir")?)),
            "--content-dir" => {
                content_dir = Some(PathBuf::from(take_arg(args, &mut i, "--content-dir")?))
            }
            "--config-dir" => {
                config_dir = Some(PathBuf::from(take_arg(args, &mut i, "--config-dir")?))
            }
            "--active-mods" => {
                active_mods = parse_csv_u64(&take_arg(args, &mut i, "--active-mods")?)?
            }
            "--work-dir" => work_dir = PathBuf::from(take_arg(args, &mut i, "--work-dir")?),
            "--bind" => bind_ip = take_arg(args, &mut i, "--bind")?,
            "--port" => port = parse_num(&take_arg(args, &mut i, "--port")?, "--port")?,
            "--query-port" => {
                query_port = parse_num(&take_arg(args, &mut i, "--query-port")?, "--query-port")?
            }
            "--rcon-port" => {
                rcon_port = parse_num(&take_arg(args, &mut i, "--rcon-port")?, "--rcon-port")?
            }
            "--rcon-password" => rcon_password = take_arg(args, &mut i, "--rcon-password")?,
            "--inject-fault-after" => {
                inject_fault_after = Some(parse_num(
                    &take_arg(args, &mut i, "--inject-fault-after")?,
                    "--inject-fault-after",
                )?)
            }
            "--no-fault" => no_fault = true,
            "--fault-kind" => {
                let k = take_arg(args, &mut i, "--fault-kind")?;
                fault_kind = match k.as_str() {
                    "drop-actor" => FaultInjection::DropActor,
                    "drop-dino" => FaultInjection::DropDino,
                    "drop-item" => FaultInjection::DropItem,
                    "mutate-property" => FaultInjection::MutateProperty,
                    "corrupt-save-bytes" => FaultInjection::CorruptSaveBytes,
                    "drop-profile" => FaultInjection::DropProfile,
                    "corrupt-tribe" => FaultInjection::CorruptTribe,
                    other => return Err(format!("unknown --fault-kind '{other}'")),
                };
            }
            "--report-out" => {
                report_out = Some(PathBuf::from(take_arg(args, &mut i, "--report-out")?))
            }
            other => return Err(format!("unknown soak flag '{other}'")),
        }
        i += 1;
    }

    let save_file = save_file.ok_or_else(|| "soak requires --save-file <path>".to_string())?;
    let effective_fault_round = if no_fault {
        None
    } else {
        Some(inject_fault_after.unwrap_or(rounds / 2))
    };

    let cfg = SoakConfig {
        rounds,
        map_name,
        save_file,
        save_dir,
        content_dir,
        config_dir,
        active_mods,
        work_dir,
        bind_ip,
        port,
        query_port,
        rcon_port,
        rcon_password,
        inject_fault_after_round: effective_fault_round,
        fault_kind,
        self_exe,
    };

    let summary = run_live_soak(cfg)?;

    println!(
        "arkhandover soak [{}] rounds={}/{} ports=(game={},a2s={},rcon={}) mods={} lost_entities={}",
        if summary.passed { "PASS" } else { "FAIL" },
        summary.rounds_completed,
        summary.rounds_requested,
        summary.port,
        summary.query_port,
        summary.rcon_port,
        summary.active_mods.len(),
        summary.total_lost_entities,
    );
    println!(
        "  baseline: bytes={} objects={} dinos={} (wild={},tamed={}) structures={} items={} inventories={} profiles={} tribes={}",
        summary.baseline.save_bytes,
        summary.baseline.objects_total,
        summary.baseline.dinos_total,
        summary.baseline.wild_dinos,
        summary.baseline.tamed_dinos,
        summary.baseline.structures_total,
        summary.baseline.items_total,
        summary.baseline.inventories_total,
        summary.baseline.profiles.len(),
        summary.baseline.tribes.len(),
    );
    for r in &summary.rounds {
        println!(
            "  round {:02}: pid {}->{} owning_id {}->{} boot={:.1}ms save={:.1}ms swap={:.1}ms (rel={:.1}ms resume={:.1}ms a2s={:.1}ms) rss={:.1}MiB mods={} objs={} dinos={} structs={} items={} inv={} prof={} tribe={} byte_id={} lost={}",
            r.round,
            r.old_pid,
            r.new_pid,
            r.old_owning_id,
            r.new_owning_id,
            r.standby_boot_ms,
            r.save_ms,
            r.total_swap_ms,
            r.socket_release_ms,
            r.resume_ms,
            r.a2s_cutover_ms,
            r.live_rss_mb,
            r.mods_advertised,
            r.objects,
            r.dinos,
            r.structures,
            r.items,
            r.inventories,
            r.profiles,
            r.tribes,
            r.byte_identical,
            r.lost_total,
        );
    }
    if let Some(ref rb) = summary.rollback {
        println!(
            "  rollback [{}]: after_round={} fault={} violations={} standby_pid={} aborted={} outgoing_pid={} owning_id_kept={} rollback_ms={:.1}ms",
            if rb.passed { "PASS" } else { "FAIL" },
            rb.after_round,
            rb.injected_fault,
            rb.violations.len(),
            rb.standby_pid,
            rb.standby_aborted_cleanly,
            rb.outgoing_pid_preserved,
            rb.outgoing_owning_id_preserved,
            rb.rollback_ms,
        );
    }
    println!(
        "  totals: mean_boot={:.1}ms max_boot={:.1}ms mean_swap={:.1}ms max_swap={:.1}ms mean_resume={:.1}ms max_rss={:.1}MiB elapsed={:.2}s",
        summary.mean_standby_boot_ms,
        summary.max_standby_boot_ms,
        summary.mean_swap_ms,
        summary.max_swap_ms,
        summary.mean_resume_ms,
        summary.max_rss_mb,
        summary.total_elapsed_ms / 1_000.0,
    );

    if let Some(ref out_p) = report_out {
        atomic_write_str(out_p, &summary.to_json())?;
    }

    if !summary.passed {
        return Err("soak failed".into());
    }
    Ok(())
}

fn cmd_parity_probe(args: &[String]) -> Result<(), String> {
    let mut save_file: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut cfg = ProbeConfig::default();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--save-file" => save_file = Some(PathBuf::from(take_arg(args, &mut i, "--save-file")?)),
            "--out" => out_path = Some(PathBuf::from(take_arg(args, &mut i, "--out")?)),
            "--run" => cfg.run_id = take_arg(args, &mut i, "--run")?,
            "--empty-secs" => {
                cfg.empty_secs = parse_num(&take_arg(args, &mut i, "--empty-secs")?, "--empty-secs")?
            }
            "--route-secs" => {
                cfg.route_secs = parse_num(&take_arg(args, &mut i, "--route-secs")?, "--route-secs")?
            }
            "--seed" => cfg.seed = parse_num(&take_arg(args, &mut i, "--seed")?, "--seed")?,
            "--waypoints" => {
                cfg.waypoints = parse_num(&take_arg(args, &mut i, "--waypoints")?, "--waypoints")?
            }
            "--tick-hz" => {
                cfg.tick_hz = parse_num(&take_arg(args, &mut i, "--tick-hz")?, "--tick-hz")?
            }
            "--freeze-wild" => cfg.freeze_wild = true,
            "--strict-fixture" => cfg.include_extended_metrics = false,
            other => return Err(format!("unknown parity-probe flag '{other}'")),
        }
        i += 1;
    }

    let save_file = save_file.ok_or_else(|| "parity-probe requires --save-file <path>".to_string())?;
    let bytes = std::fs::read(&save_file)
        .map_err(|e| format!("read {}: {e}", save_file.display()))?;
    cfg.save_bytes_hint = bytes.len();
    let (mut world, stats) = World::load_save_bytes(&bytes)?;
    let outcome = run_world_parity_probe(&mut world, cfg);

    if let Some(ref p) = out_path {
        atomic_write_str(p, &outcome.jsonl)?;
    } else {
        print!("{}", outcome.jsonl);
    }

    eprintln!(
        "arkhandover parity-probe: run={} objs={} wild_spots={} waypoints={} samples={} frames={} near_moving_dino_s={} mean_near_awake={:.1} mean_near_speed={:.1}cm/s mean_tick={:.3}ms peak_rss={:.1}MiB elapsed={:.1}ms",
        outcome.start.run,
        stats.objects_loaded,
        outcome.start.wild_spots,
        outcome.start.waypoints.len(),
        outcome.samples.len(),
        outcome.total_frames,
        outcome.near_moving_dino_seconds,
        outcome.route_mean_near_awake,
        outcome.route_mean_near_speed,
        outcome.mean_tick_ms,
        outcome.peak_rss_mb,
        outcome.elapsed_ms,
    );
    Ok(())
}

fn cmd_verify_diff(args: &[String]) -> Result<(), String> {
    let mut positional: Vec<PathBuf> = Vec::new();
    let mut before_dir: Option<PathBuf> = None;
    let mut after_dir: Option<PathBuf> = None;
    let mut structural = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--before-dir" => {
                before_dir = Some(PathBuf::from(take_arg(args, &mut i, "--before-dir")?))
            }
            "--after-dir" => {
                after_dir = Some(PathBuf::from(take_arg(args, &mut i, "--after-dir")?))
            }
            "--structural" => structural = true,
            other if other.starts_with("--") => {
                return Err(format!("unknown verify-diff flag '{other}'"));
            }
            path => positional.push(PathBuf::from(path)),
        }
        i += 1;
    }

    if positional.len() != 2 {
        return Err("verify-diff requires <before.ark> <after.ark>".into());
    }
    let policy = if structural {
        HandoffPolicy::ZeroLossStructural
    } else {
        HandoffPolicy::StrictByteIdentical
    };
    let rep = verify_handoff_files(
        &positional[0],
        &positional[1],
        before_dir.as_deref(),
        after_dir.as_deref(),
        policy,
    )?;
    println!("{}", rep.to_json());
    if !rep.passed {
        for v in &rep.violations {
            eprintln!("  VIOLATION: {v}");
        }
        return Err("integrity verification failed".into());
    }
    Ok(())
}

fn take_arg(args: &[String], i: &mut usize, flag: &str) -> Result<String, String> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn parse_num<T: std::str::FromStr>(raw: &str, flag: &str) -> Result<T, String> {
    raw.parse::<T>()
        .map_err(|_| format!("invalid value '{raw}' for {flag}"))
}

fn parse_csv_u64(raw: &str) -> Result<Vec<u64>, String> {
    let mut out = Vec::new();
    for tok in raw.split(',') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let id = t
            .parse::<u64>()
            .map_err(|_| format!("invalid mod ID '{t}'"))?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}
