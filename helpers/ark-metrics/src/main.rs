//! CLI for ark-metrics: ingest, query, compare, catalog, and summary over the indexed JSONL store.
use ark_metrics::{
    BenchmarkRun, HumanOutcome, MetricMeta, MetricsStore, Pillar, RegressionStatus, Renderer, RunFilter, Variant,
    all_meta, by_outcome, by_pillar, compare_stock_vs_ours,
};
use std::path::{Path, PathBuf};

const DEFAULT_STORE_DIR: &str = "/srv/ark/metrics";

fn usage() -> &'static str {
    "Usage:
  ark-metrics catalog [--pillar <name>] [--outcome <name>] [--json]
  ark-metrics ingest [--store <dir>] <path> [<path>...] [--json]
  ark-metrics query [--store <dir>] [--kind runs|server] [--map <m>] [--scenario <s>] [--variant stock|ours] [--renderer <r>] [--players <n>] [--limit <n>] [--json]
  ark-metrics compare [--store <dir>] (--stock <id-or-file> --ours <id-or-file> | --scenario <s> [--map <m>] [--players <n>]) [--json]
  ark-metrics summary [--store <dir>] [--json]"
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{}", usage());
        return;
    }
    let res = match args[0].as_str() {
        "catalog" => cmd_catalog(&args[1..]),
        "ingest" => cmd_ingest(&args[1..]),
        "query" => cmd_query(&args[1..]),
        "compare" => cmd_compare(&args[1..]),
        "summary" => cmd_summary(&args[1..]),
        other => Err(format!("unknown subcommand '{other}'\n\n{}", usage())),
    };
    if let Err(e) = res {
        eprintln!("ark-metrics: {e}");
        std::process::exit(1);
    }
}

fn next_val<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn cmd_catalog(args: &[String]) -> Result<(), String> {
    let mut pillar: Option<Pillar> = None;
    let mut outcome: Option<HumanOutcome> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pillar" => {
                let raw = next_val(args, &mut i, "--pillar")?;
                pillar = Some(Pillar::from_str_loose(raw).ok_or_else(|| format!("unknown pillar '{raw}'"))?);
            }
            "--outcome" => {
                let raw = next_val(args, &mut i, "--outcome")?;
                outcome = Some(HumanOutcome::from_str_loose(raw).ok_or_else(|| format!("unknown outcome '{raw}'"))?);
            }
            "--json" => json = true,
            other => return Err(format!("unknown option '{other}'")),
        }
        i += 1;
    }
    let mut items: Vec<MetricMeta> = match (pillar, outcome) {
        (Some(p), None) => by_pillar(p),
        (None, Some(o)) => by_outcome(o),
        (Some(p), Some(o)) => by_pillar(p).into_iter().filter(|m| m.outcome == o).collect(),
        (None, None) => all_meta(),
    };
    items.sort_by_key(|m| (m.pillar, m.key));
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| format!("encode json: {e}"))?
        );
    } else {
        println!("{} metrics in catalog:", items.len());
        for m in items {
            let unit = m.unit.suffix();
            let u = if unit.is_empty() { "count" } else { unit };
            println!(
                "  {:40} [{:15} | {:17} | {:10}] {}",
                m.key,
                m.pillar.as_str(),
                m.outcome.as_str(),
                u,
                m.label
            );
        }
    }
    Ok(())
}

fn cmd_ingest(args: &[String]) -> Result<(), String> {
    let mut store_dir = PathBuf::from(DEFAULT_STORE_DIR);
    let mut paths = Vec::new();
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store_dir = PathBuf::from(next_val(args, &mut i, "--store")?),
            "--json" => json = true,
            other if other.starts_with('-') => return Err(format!("unknown option '{other}'")),
            p => paths.push(PathBuf::from(p)),
        }
        i += 1;
    }
    if paths.is_empty() {
        return Err("ingest requires at least one file path".into());
    }
    let store = MetricsStore::open(&store_dir)?;
    let mut total = ark_metrics::IngestReport::default();
    for p in paths {
        let rep = store.ingest_file(&p)?;
        total.runs_ingested += rep.runs_ingested;
        total.server_frames_ingested += rep.server_frames_ingested;
        total.client_frames_ingested += rep.client_frames_ingested;
        total.skipped_lines += rep.skipped_lines;
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&total).map_err(|e| format!("encode json: {e}"))?
        );
    } else {
        println!(
            "ingested into {}: runs={}, server_frames={}, client_frames={}, skipped={}",
            store.root().display(),
            total.runs_ingested,
            total.server_frames_ingested,
            total.client_frames_ingested,
            total.skipped_lines
        );
    }
    Ok(())
}

fn cmd_query(args: &[String]) -> Result<(), String> {
    let mut store_dir = PathBuf::from(DEFAULT_STORE_DIR);
    let mut kind = "runs".to_string();
    let mut filter = RunFilter::default();
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store_dir = PathBuf::from(next_val(args, &mut i, "--store")?),
            "--kind" => kind = next_val(args, &mut i, "--kind")?.to_string(),
            "--map" => filter.map = Some(next_val(args, &mut i, "--map")?.to_string()),
            "--scenario" => filter.scenario = Some(next_val(args, &mut i, "--scenario")?.to_string()),
            "--git-sha" => filter.git_sha = Some(next_val(args, &mut i, "--git-sha")?.to_string()),
            "--variant" => {
                let raw = next_val(args, &mut i, "--variant")?;
                filter.variant = Some(Variant::from_str_loose(raw).ok_or_else(|| format!("unknown variant '{raw}'"))?);
            }
            "--renderer" => {
                let raw = next_val(args, &mut i, "--renderer")?;
                filter.renderer =
                    Some(Renderer::from_str_loose(raw).ok_or_else(|| format!("unknown renderer '{raw}'"))?);
            }
            "--players" => {
                let raw = next_val(args, &mut i, "--players")?;
                filter.player_count = Some(raw.parse().map_err(|_| format!("invalid --players '{raw}'"))?);
            }
            "--since-ms" => {
                let raw = next_val(args, &mut i, "--since-ms")?;
                filter.since_ms = Some(raw.parse().map_err(|_| format!("invalid --since-ms '{raw}'"))?);
            }
            "--until-ms" => {
                let raw = next_val(args, &mut i, "--until-ms")?;
                filter.until_ms = Some(raw.parse().map_err(|_| format!("invalid --until-ms '{raw}'"))?);
            }
            "--limit" => {
                let raw = next_val(args, &mut i, "--limit")?;
                filter.limit = Some(raw.parse().map_err(|_| format!("invalid --limit '{raw}'"))?);
            }
            "--json" => json = true,
            other => return Err(format!("unknown option '{other}'")),
        }
        i += 1;
    }
    let store = MetricsStore::open(&store_dir)?;
    match kind.as_str() {
        "runs" => {
            let runs = store.query_runs(&filter)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&runs).map_err(|e| format!("encode json: {e}"))?
                );
            } else {
                println!("{} runs:", runs.len());
                for r in runs {
                    println!(
                        "  {} | {:?} | {:?} | map={} | scenario={} | {}p | {} metrics",
                        r.id,
                        r.variant,
                        r.renderer,
                        r.map,
                        r.scenario,
                        r.player_count,
                        r.metrics.len()
                    );
                }
            }
        }
        "server" => {
            let frames =
                store.query_server_frames(filter.map.as_deref(), filter.since_ms, filter.until_ms, filter.limit)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&frames).map_err(|e| format!("encode json: {e}"))?
                );
            } else {
                println!("{} server frames:", frames.len());
                for f in frames {
                    println!(
                        "  ts={} map={} hz={:.1} p99={:.2}ms players={} rss={:.0}MB overhead={:.0}us/min",
                        f.timestamp_ms,
                        f.map,
                        f.tick.tick_hz,
                        f.tick.p99_ms,
                        f.world.online_players,
                        f.process.rss_mb,
                        f.telemetry_us_per_min
                    );
                }
            }
        }
        other => return Err(format!("unknown --kind '{other}' (expected runs or server)")),
    }
    Ok(())
}

fn load_run_arg(store: &MetricsStore, spec: &str) -> Result<BenchmarkRun, String> {
    let p = Path::new(spec);
    if p.is_file() {
        let raw = std::fs::read_to_string(p).map_err(|e| format!("read {}: {e}", p.display()))?;
        return serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", p.display()));
    }
    store
        .get_run(spec)?
        .ok_or_else(|| format!("run '{spec}' not found in store {}", store.root().display()))
}

fn cmd_compare(args: &[String]) -> Result<(), String> {
    let mut store_dir = PathBuf::from(DEFAULT_STORE_DIR);
    let mut stock_spec: Option<String> = None;
    let mut ours_spec: Option<String> = None;
    let mut scenario: Option<String> = None;
    let mut map: Option<String> = None;
    let mut players: Option<u32> = None;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store_dir = PathBuf::from(next_val(args, &mut i, "--store")?),
            "--stock" => stock_spec = Some(next_val(args, &mut i, "--stock")?.to_string()),
            "--ours" => ours_spec = Some(next_val(args, &mut i, "--ours")?.to_string()),
            "--scenario" => scenario = Some(next_val(args, &mut i, "--scenario")?.to_string()),
            "--map" => map = Some(next_val(args, &mut i, "--map")?.to_string()),
            "--players" => {
                let raw = next_val(args, &mut i, "--players")?;
                players = Some(raw.parse().map_err(|_| format!("invalid --players '{raw}'"))?);
            }
            "--json" => json = true,
            other => return Err(format!("unknown option '{other}'")),
        }
        i += 1;
    }
    let store = MetricsStore::open(&store_dir)?;
    let (stock, ours) = match (stock_spec, ours_spec, scenario) {
        (Some(s), Some(o), _) => (load_run_arg(&store, &s)?, load_run_arg(&store, &o)?),
        (_, _, Some(sc)) => store
            .latest_pair(&sc, map.as_deref(), players)?
            .ok_or_else(|| format!("no stock+ours pair found for scenario '{sc}'"))?,
        _ => return Err("compare requires either (--stock & --ours) or --scenario".into()),
    };
    let report = compare_stock_vs_ours(&stock, &ours);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| format!("encode json: {e}"))?
        );
    } else {
        println!(
            "Compare {} vs {} ({}, map={}, {}p): {} improved, {} neutral, {} regressed",
            report.stock_id,
            report.ours_id,
            report.scenario,
            report.map,
            report.player_count,
            report.improved_count,
            report.neutral_count,
            report.regressed_count
        );
        for row in report.rows {
            let tag = match row.status {
                RegressionStatus::Improved => "+",
                RegressionStatus::Neutral => "=",
                RegressionStatus::Regressed => "!",
            };
            println!("  [{tag}] {:36} {}", row.label, row.summary);
        }
    }
    Ok(())
}

fn cmd_summary(args: &[String]) -> Result<(), String> {
    let mut store_dir = PathBuf::from(DEFAULT_STORE_DIR);
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--store" => store_dir = PathBuf::from(next_val(args, &mut i, "--store")?),
            "--json" => json = true,
            other => return Err(format!("unknown option '{other}'")),
        }
        i += 1;
    }
    let store = MetricsStore::open(&store_dir)?;
    let sum = store.summary()?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&sum).map_err(|e| format!("encode json: {e}"))?
        );
    } else {
        println!(
            "Store {}:\n  runs: {} (stock={}, ours={})\n  telemetry frames: server={}, client={}\n  maps: {}\n  scenarios: {}",
            sum.store_dir,
            sum.total_runs,
            sum.stock_runs,
            sum.ours_runs,
            sum.server_frames,
            sum.client_frames,
            if sum.maps.is_empty() {
                "-".into()
            } else {
                sum.maps.join(", ")
            },
            if sum.scenarios.is_empty() {
                "-".into()
            } else {
                sum.scenarios.join(", ")
            },
        );
    }
    Ok(())
}
