//! The `ark` command on the server: the same actions as the website, from a shell.
//! It talks to the running panel over localhost with the token in `/srv/ark/.token`, so
//! the website and the command share one set of jobs, backups and activity log.
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PANEL_CALL_READ_TIMEOUT: Duration = Duration::from_secs(30);
const PANEL_CALL_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const SSE_READ_TIMEOUT: Duration = Duration::from_secs(5);
const SSE_RECONNECT_GAP: Duration = Duration::from_millis(500);

pub const HELP: &str = "\
ark                          the cluster at a glance
ark env [--json]             sub-second local snapshot (live maps, hashes, testmaps, Wine maps, payload)
ark start <map>|all          start a map (or every map in the cluster)
ark stop <map>|all           save and stop a map (or every running map)
ark restart <map>|running    restart a map (or every running one)
ark save <map>               save a map's world now
ark wait <map> ready|stopped|players [--count N|--empty]
                             wait on log/journal events (no sleeps; exits non-zero on crash)
ark players                  who is on, per map
ark dinos <map> [--all|--json]  wild dino census (species, levels, aggression, spawn zones)
ark say <message>            message everyone on every map
ark run <map>|all <command>  admin command with real output (cluster maps & testmaps)
ark logs <map>               follow a map or testmap's server log
ark diag-reports [--since 24h|7d|<unix>] [--crash] [--limit N] [--json]
                             opt-in client diagnostics + this server's crash/restart reports
ark testmap hold <name> [up options]   up while this command's input stays open (ssh session, tool run)
ark testmap up <name> [--owner <who>] [--map <Map>] [--from-save <Map>] [--mods <ids>] [--livemods <so>] [--no-dinos] [--offpc-client] [--supervised] [--prod-gate] [--wait]
ark testmap down <name> [--purge]
ark testmap list | status <name> [--json]
                             isolated test servers (own unit, ports, save, log, owner lock)
ark staging up|status|refresh [--map <Map>] [--max-age-days <N>] [--force] [--json]
                             keep resident stage-theisland up (zswap reclaimed, 3 Hz idle) for <=2 s staging
ark stage <livemods|arkfix|mod|spawns> <artifact> --map <Map> [--testmap <name>] [--client-mode swarm|warm|none] [--wait-client]
                             verify a change on a staging copy of <Map>'s save with a client connected
ark stage all --map <Map> [--livemods <so>] [--arkfix <so>] [--client-mode swarm|warm|none] [--dry-run]
                             both staged libraries in one combined ~1.5 s pass; builds that passed are skipped
ark release prepare|start|execute|status|watch|rollback ...
                             durable VPS-side atomic release state machine (panel + all 6 maps + client payload)
ark promote <livemods|arkfix|mod|spawns> <artifact> [--maps <list>|all] [--canary <empty-map>] [--empty-only] [--dry-run] | --testmap <name>
                             roll out a staging-passed change (empty map canary first, save populated maps,
                             then every other map at once); --testmap targets a --prod-gate --supervised
                             testmap standing in for a live map
ark promote all [--livemods <so>] [--arkfix <so>] [--maps <list>|all] [--dry-run [--json]]
                             both staged libraries, only where a map doesn't run them yet: one canary
                             proves both, then in-place maps all at once, handovers two at a time
ark rollback web | <map>     roll back the website or restore a map to its last known-good state
ark gate [status | log [N] | unblock <sha256> | reset-breaker <map>]
                             inspect staging passes, blocked hashes, and live-map change audit log
ark vigil <command> [args...]
                             Vigil read-only anti-cheat admin CLI (status, players, inspect, label, watch...)
ark save-census <a.ark> [<b.ark>]
                             what a world save holds (creatures, tames, items, structures); with
                             two saves, every class whose count differs
ark backup                   back up every world now
ark backups                  list backups
ark restore-map <map> [latest|<backup.tar.gz>]
                             fast 1-map save restore (~15 s, other maps untouched)
ark update                   update the server files (running maps restart)
ark password owner|friend <new>
ark serve                    run the website (the ark-panel service does this)

Maps can be named loosely (island, ragnarok, aberration, extinction, genesis, gen2...) or by testmap name.";

fn call(token: &str, listen: &str, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let mut s = TcpStream::connect(listen).map_err(|e| format!("the panel isn't answering on {listen} ({e}); is ark-panel running?"))?;
    let _ = s.set_read_timeout(Some(PANEL_CALL_READ_TIMEOUT));
    let _ = s.set_write_timeout(Some(PANEL_CALL_WRITE_TIMEOUT));
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut resp = String::new();
    s.read_to_string(&mut resp).map_err(|e| e.to_string())?;
    let (head, body) = resp.split_once("\r\n\r\n").unwrap_or((&resp, ""));
    let ok = head.split_whitespace().nth(1).is_some_and(|c| c.starts_with('2'));
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if ok { Ok(v) } else { Err(v["error"].as_str().unwrap_or(head.lines().next().unwrap_or("error")).to_string()) }
}

struct Panel {
    token: String,
    listen: String,
    ark_dir: std::path::PathBuf,
}

impl Panel {
    fn get(&self, path: &str) -> Result<Value, String> {
        call(&self.token, &self.listen, "GET", path, None)
    }
    fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        call(&self.token, &self.listen, "POST", path, Some(&body))
    }

    /// The map a loose name means: exact map name, or a unique match on the map name or
    /// the name players see, ignoring case and spaces.
    fn map(&self, name: &str) -> Result<(String, String), String> {
        let s = self.get("/api/status")?;
        let norm = |x: &str| x.to_lowercase().replace([' ', '_', '-'], "");
        let want = norm(name);
        let maps: Vec<(String, String)> = s["maps"].as_array().into_iter().flatten().map(|m| (m["map"].as_str().unwrap_or("").to_string(), m["title"].as_str().unwrap_or("").to_string())).collect();
        if let Some(m) = maps.iter().find(|(m, t)| norm(m) == want || norm(t) == want) {
            return Ok(m.clone());
        }
        let hits: Vec<&(String, String)> = maps.iter().filter(|(m, t)| norm(m).contains(&want) || norm(t).contains(&want)).collect();
        match hits[..] {
            [one] => Ok(one.clone()),
            [] => Err(format!("no map called {name}; the cluster has {}", maps.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join(", "))),
            _ => Err(format!("{name} could be {}", hits.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>().join(" or "))),
        }
    }

    fn check_job(&self, id: &Value, shown: &mut usize) -> Result<Option<Result<(), String>>, String> {
        let s = self.get("/api/status")?;
        // A job that vanished never reported its end (the website restarted under it):
        // that is not a success.
        let Some(job) = s["jobs"].as_array().and_then(|j| j.iter().find(|j| j["id"] == *id)).cloned() else {
            return Err(format!("job {id} disappeared before it finished (website restarted?); check the map with `ark`"));
        };
        let log = job["log"].as_array().cloned().unwrap_or_default();
        if log.len() < *shown {
            *shown = 0;
        }
        let mut printed = false;
        for l in log.iter().skip(*shown) {
            println!("  {}", l.as_str().unwrap_or(""));
            printed = true;
        }
        if printed {
            let _ = std::io::stdout().flush();
        }
        *shown = log.len();
        if job["running"] != true {
            return Ok(Some(if job["ok"] == true {
                Ok(())
            } else {
                Err(format!("{} failed", job["name"].as_str().unwrap_or("job")))
            }));
        }
        Ok(None)
    }

    fn open_events_stream(&self, read_timeout: Duration) -> Result<BufReader<TcpStream>, String> {
        let mut s = TcpStream::connect(&self.listen).map_err(|e| e.to_string())?;
        let _ = s.set_read_timeout(Some(read_timeout));
        let _ = s.set_write_timeout(Some(PANEL_CALL_WRITE_TIMEOUT));
        // Request `Connection: close` so a finished chunked SSE stream closes TCP instead of
        // parking on a keep-alive socket after `0\r\n\r\n`.
        let req = format!(
            "GET /api/events HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n",
            self.token
        );
        s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(s);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).map_err(|e| e.to_string())?;
        if !status_line.split_whitespace().nth(1).is_some_and(|c| c.starts_with('2')) {
            return Err(format!("SSE /api/events returned {}", status_line.trim()));
        }
        loop {
            let mut hdr = String::new();
            let n = reader.read_line(&mut hdr).map_err(|e| e.to_string())?;
            if n == 0 || hdr == "\r\n" || hdr == "\n" {
                break;
            }
        }
        Ok(reader)
    }

    /// Prints the log of the job a request started as it runs, streaming `/api/events` SSE
    /// with bounded read timeouts, chunked-EOF handling, and a clean reconnect fallback.
    fn follow(&self, started: Value) -> Result<(), String> {
        self.follow_with_timeouts(started, SSE_READ_TIMEOUT, SSE_RECONNECT_GAP)
    }

    fn follow_with_timeouts(&self, started: Value, read_timeout: Duration, reconnect_gap: Duration) -> Result<(), String> {
        let id = started["job"].clone();
        let mut shown = 0;
        if let Some(done) = self.check_job(&id, &mut shown)? {
            return done;
        }
        loop {
            if let Ok(mut reader) = self.open_events_stream(read_timeout) {
                if let Some(done) = self.check_job(&id, &mut shown)? {
                    return done;
                }
                let mut saw_data = false;
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) => {
                            let trimmed = line.trim_end_matches(['\r', '\n']);
                            if trimmed == "0" && !saw_data {
                                // HTTP/1.1 chunked transfer terminator (`0\r\n\r\n`): end of stream.
                                break;
                            }
                            if trimmed.starts_with("data:") {
                                saw_data = true;
                            } else if trimmed.is_empty() && saw_data {
                                saw_data = false;
                                if let Some(done) = self.check_job(&id, &mut shown)? {
                                    return done;
                                }
                            }
                        }
                        Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                            // Silence or keep-alive-only stream: verify job status so we never hang.
                            if let Some(done) = self.check_job(&id, &mut shown)? {
                                return done;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            if let Some(done) = self.check_job(&id, &mut shown)? {
                return done;
            }
            std::thread::sleep(reconnect_gap);
        }
    }
}

fn status(p: &Panel) -> Result<(), String> {
    let s = p.get("/api/status")?;
    println!("{}  ·  join password {}", s["join"]["name"].as_str().unwrap_or("ARK"), s["join"]["password"].as_str().filter(|x| !x.is_empty()).unwrap_or("(none)"));
    println!();
    for m in s["maps"].as_array().into_iter().flatten() {
        let state = m["state"].as_str().unwrap_or("");
        let detail = if m["stats"].is_null() {
            String::new()
        } else {
            let st = &m["stats"];
            let up = st["uptime_s"].as_u64().unwrap_or(0);
            format!(
                "{} on   {:>4.1} GB   CPU {:>3.0}%   up {}h{:02}m",
                m["players"].as_array().map(|a| a.len()).unwrap_or(0),
                st["ram_mb"].as_f64().unwrap_or(0.0) / 1024.0,
                st["cpu_percent"].as_f64().unwrap_or(0.0),
                up / 3600,
                up % 3600 / 60
            )
        };
        println!("  {:<16} {:<9} {detail}", m["title"].as_str().unwrap_or(""), state);
    }
    for j in s["jobs"].as_array().into_iter().flatten().filter(|j| j["running"] == true) {
        println!("\n  working: {} (by {})", j["name"].as_str().unwrap_or(""), j["by"].as_str().unwrap_or(""));
    }
    Ok(())
}

fn run_async<F: std::future::Future<Output = Result<String, String>>>(fut: F) -> Result<String, String> {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.block_on(fut)
    } else {
        tokio::runtime::Runtime::new()
            .map_err(|e| format!("failed to create async runtime: {e}"))?
            .block_on(fut)
    }
}

/// Resolves the `vigilctl` binary path and argument vector for `ark vigil <subcommand...>`.
/// Automatically supplies `--config <ark_dir>/vigil/vigil.json` unless already specified by the caller.
pub fn build_vigilctl_command(ark_dir: &Path, args: &[&str]) -> (PathBuf, Vec<String>) {
    let bin = ark_dir.join("vigil/bin/vigilctl");
    let cfg = ark_dir.join("vigil/vigil.json");
    let has_config = args.iter().any(|&a| a == "--config" || a.starts_with("--config="));
    let mut argv = Vec::with_capacity(args.len() + 2);
    if !has_config {
        argv.push("--config".to_string());
        argv.push(cfg.to_string_lossy().into_owned());
    }
    if args.is_empty() {
        argv.push("--help".to_string());
    } else {
        argv.extend(args.iter().map(|s| (*s).to_string()));
    }
    (bin, argv)
}

fn cmd_vigil(ark_dir: &Path, args: &[&str]) -> Result<(), String> {
    let (bin, argv) = build_vigilctl_command(ark_dir, args);
    if !bin.exists() {
        return Err(format!("vigilctl not found at {}; is Vigil deployed?", bin.display()));
    }
    let status = std::process::Command::new(&bin)
        .args(&argv)
        .status()
        .map_err(|e| format!("failed to launch {}: {e}", bin.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("vigilctl exited with {status}"))
    }
}

fn cmd_restore_map(c: &crate::config::Config, rest: &[&str]) -> Result<(), String> {
    let (map_arg, which) = match rest {
        [map] => (*map, "latest"),
        [map, backup] => (*map, *backup),
        _ => return Err("usage: ark restore-map <map> [latest|<backup.tar.gz>]".into()),
    };
    let info = c.resolve_map(map_arg)?;
    println!("restoring {} from {which} (other maps untouched)...", info.title);
    let restored = run_async(crate::server::restore_map_fast(c, &info.map, which))?;
    println!("restored {} from {restored} and started {}", info.title, info.map);
    Ok(())
}

fn save_census(files: &[&str]) -> Result<(), String> {
    let cs = files.iter().map(|f| crate::arksplit::census(Path::new(f))).collect::<Result<Vec<_>, _>>()?;
    let row = |label: &str, f: &dyn Fn(&crate::arksplit::Census) -> usize| {
        let vals: Vec<String> = cs.iter().map(|c| format!("{:>9}", f(c))).collect();
        println!("{label:<16}{}", vals.join(" "));
    };
    println!("{:<16}{}", "", files.iter().map(|f| format!("{:>9}", Path::new(f).file_name().and_then(|n| n.to_str()).unwrap_or(f).chars().take(9).collect::<String>())).collect::<Vec<_>>().join(" "));
    row("objects", &|c| c.objects);
    row("wild creatures", &|c| c.wild_creatures);
    row("tamed creatures", &|c| c.tamed_creatures);
    row("player pawns", &|c| c.player_pawns);
    row("items", &|c| c.items);
    row("owned other", &|c| c.owned_other);
    if let [a, b] = &cs[..] {
        let classes: std::collections::BTreeSet<&String> = a.by_class.keys().chain(b.by_class.keys()).collect();
        let diffs: Vec<_> = classes
            .into_iter()
            .filter_map(|k| {
                let (x, y) = (a.by_class.get(k).copied().unwrap_or(0), b.by_class.get(k).copied().unwrap_or(0));
                (x != y).then_some((k, x, y))
            })
            .collect();
        println!("{} of {} classes differ in count", diffs.len(), a.by_class.len().max(b.by_class.len()));
        for (k, x, y) in diffs {
            println!("  {k:<60} {x:>7} {y:>7}");
        }
        let tamed: std::collections::BTreeSet<&String> = a.tamed_by_class.keys().chain(b.tamed_by_class.keys()).collect();
        for k in tamed {
            let (x, y) = (a.tamed_by_class.get(k).copied().unwrap_or(0), b.tamed_by_class.get(k).copied().unwrap_or(0));
            if x != y {
                println!("  tamed {k:<54} {x:>7} {y:>7}");
            }
        }
    }
    Ok(())
}

pub fn run(args: &[String], config: &Path) -> Result<(), String> {
    let c = crate::config::Config::load(config)?;
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    // Commands that operate directly on local state / systemd / RCON (work even if ark-panel is down).
    match a[..] {
        ["env", ref rest @ ..] => return crate::env::cmd_env(&c, rest),
        ["diag-reports", ref rest @ ..] => return crate::routes::diag_reports::cmd(&c, rest),
        ["wait", ref rest @ ..] => return crate::wait::cmd_wait(&c, rest),
        ["testmap", ref rest @ ..] => return crate::testmap::cmd(&c, rest),
        ["staging", ref rest @ ..] => return crate::testmap::cmd_staging(&c, rest),
        ["stage", ref rest @ ..] => return crate::gate::cmd_stage(&c, rest),
        ["promote", ref rest @ ..] => return crate::gate::cmd_promote(&c, rest),
        ["release", ref rest @ ..] => return crate::gate::cmd_release(&c, rest),
        ["rollback", ref rest @ ..] => return crate::gate::cmd_rollback(&c, rest),
        ["gate", ref rest @ ..] => return crate::gate::cmd_gate(&c, rest),
        ["vigil", ref rest @ ..] => return cmd_vigil(&c.ark_dir, rest),
        ["restore-map", ref rest @ ..] => return cmd_restore_map(&c, rest),
        ["save-census", ref files @ ..] if (1..=2).contains(&files.len()) => return save_census(files),
        ["help"] | ["--help"] | ["-h"] => {
            println!("{HELP}");
            return Ok(());
        }
        _ => {}
    }
    let token = std::fs::read_to_string(c.ark_dir.join(".token")).map_err(|_| "no access token; run ark as the ark user (ssh game-server)".to_string())?;
    let p = Panel { token: token.trim().to_string(), listen: c.listen.clone(), ark_dir: c.ark_dir.clone() };
    match a[..] {
        [] | ["status"] => status(&p),
        ["start", "all"] => p.post("/api/cluster/start-all", json!({})).and_then(|r| p.follow(r)),
        ["stop", "all"] => p.post("/api/cluster/stop-all", json!({})).and_then(|r| p.follow(r)),
        ["restart", "running"] | ["restart", "all"] => p.post("/api/cluster/restart-running", json!({})).and_then(|r| p.follow(r)),
        [what @ ("start" | "stop" | "restart"), ref name @ ..] if !name.is_empty() => {
            let name = &name.join(" ");
            let (map, title) = p.map(name)?;
            println!("{what} {title}");
            let r = p.post(&format!("/api/map/{map}/{what}"), json!({}))?;
            p.follow(r)
        }
        ["save", ref name @ ..] if !name.is_empty() => {
            let name = &name.join(" ");
            let (map, _) = p.map(name)?;
            let r = p.post(&format!("/api/map/{map}/save"), json!({}))?;
            println!("{}", r["reply"].as_str().unwrap_or("saved"));
            Ok(())
        }
        ["players"] => {
            let s = p.get("/api/status")?;
            for m in s["maps"].as_array().into_iter().flatten().filter(|m| m["state"] == "online") {
                let ps = m["players"].as_array().cloned().unwrap_or_default();
                println!("{} ({})", m["title"].as_str().unwrap_or(""), ps.len());
                for pl in ps {
                    println!("  {:<24} {}", pl["name"].as_str().unwrap_or(""), pl["id"].as_str().unwrap_or(""));
                }
            }
            Ok(())
        }
        ["dinos", ref rest @ ..] if !rest.is_empty() => print_dinos(&p, rest),
        ["say", ..] if a.len() > 1 => p.post("/api/broadcast", json!({ "text": a[1..].join(" ") })).map(|_| println!("sent")),
        ["run", name, ..] if a.len() > 2 => {
            let cmd_text = a[2..].join(" ");
            if let Some(tm) = crate::testmap::find(&c.ark_dir, name) {
                let target = crate::wait::target_from_testmap(&c, &tm);
                let reply = crate::wait::run_with_output(&target, &cmd_text)?;
                println!("[{}] {}", target.title, reply);
                return Ok(());
            }
            let map = if name == "all" { None } else { Some(p.map(name)?.0) };
            let r = p.post("/api/console", json!({ "text": cmd_text, "map": map }))?;
            for x in r["replies"].as_array().into_iter().flatten() {
                println!("[{}] {}", x["map"].as_str().unwrap_or(""), x["reply"].as_str().unwrap_or(""));
            }
            Ok(())
        }
        ["logs", ref name @ ..] if !name.is_empty() => {
            let name = &name.join(" ");
            let base_log = if let Some(tm) = crate::testmap::find(&c.ark_dir, name) {
                c.server_dir().join("ShooterGame/Saved/Logs").join(&tm.log_file)
            } else {
                let (map, _) = p.map(name)?;
                p.ark_dir.join("server/ShooterGame/Saved/Logs").join(format!("{map}.log"))
            };
            let siblings = crate::wait::log_sibling_paths(&base_log);
            let status = std::process::Command::new("tail")
                .args(["-q", "-n", "40", "-F"])
                .args(&siblings)
                .status()
                .map_err(|e| e.to_string())?;
            if status.success() { Ok(()) } else { Err(format!("tail exited with {status}")) }
        }
        ["backup"] => p.post("/api/cluster/backup", json!({})).and_then(|r| p.follow(r)),
        ["update"] => p.post("/api/cluster/update", json!({})).and_then(|r| p.follow(r)),
        ["backups"] => {
            let b = p.get("/api/backups")?;
            for x in b["backups"].as_array().into_iter().flatten() {
                println!("  {:<48} {:>6.0} MB", x["name"].as_str().unwrap_or(""), x["size_mb"].as_f64().unwrap_or(0.0));
            }
            Ok(())
        }
        ["password", who @ ("owner" | "friend"), new] => p.post("/api/passwords", json!({ who: new })).map(|_| println!("{who} password changed")),
        _ => Err(format!("unknown command\n\n{HELP}")),
    }
}

fn print_dinos(p: &Panel, args: &[&str]) -> Result<(), String> {
    let mut as_json = false;
    let mut show_all = false;
    let mut name_parts: Vec<&str> = Vec::new();
    for &arg in args {
        match arg {
            "--json" => as_json = true,
            "--all" => show_all = true,
            _ => name_parts.push(arg),
        }
    }
    if name_parts.is_empty() {
        return Err("usage: ark dinos <map> [--all|--json]".into());
    }
    let (map, title) = p.map(&name_parts.join(" "))?;
    let d = p.get(&format!("/api/map/{map}/dinos?refresh=1"))?;
    if as_json {
        println!("{}", serde_json::to_string_pretty(&d).unwrap_or_default());
        return Ok(());
    }
    let total = d["total_wild"].as_u64().unwrap_or(0);
    let sp_count = d["species_count"].as_u64().unwrap_or(0);
    let avg = d["avg_level"].as_f64().unwrap_or(0.0);
    let min_l = d["min_level"].as_i64().unwrap_or(0);
    let max_l = d["max_level"].as_i64().unwrap_or(0);
    let hi = d["level_120_plus"].as_u64().unwrap_or(0);
    let agg_n = d["aggressive_count"].as_u64().unwrap_or(0);
    let agg_pct = d["aggressive_pct"].as_f64().unwrap_or(0.0);
    let z_en = d["zones_enabled"].as_u64().unwrap_or(0);
    let z_bn = d["zones_below_normal"].as_u64().unwrap_or(0);
    let s5 = d["spawns_5m"].as_u64().unwrap_or(0);
    let d5 = d["deaths_5m"].as_u64().unwrap_or(0);
    let s10 = d["spawns_10m"].as_u64().unwrap_or(0);
    let d10 = d["deaths_10m"].as_u64().unwrap_or(0);
    let track_s = d["tracking_s"].as_u64().unwrap_or(0);
    let scan_ms = d["scan_ms"].as_f64().unwrap_or(0.0);

    println!("{title} — {total} wild dinos ({sp_count} species)  ·  scanned in {scan_ms:.1} ms");
    println!("  Levels:     avg {avg:.1}  (min {min_l}, max {max_l}, {hi} at 120+)");
    println!("  Aggressive: {agg_pct:.1}% ({agg_n} of {total})");
    let win_label = if track_s < 60 {
        format!("{track_s}s tracked")
    } else {
        format!("{}m tracked", track_s / 60)
    };
    println!(
        "  Zones:      {z_en} active, {z_bn} below normal  ·  last 5m: +{s5} / -{d5}  ·  10m: +{s10} / -{d10} ({win_label})"
    );

    let species = d["species"].as_array().cloned().unwrap_or_default();
    let limit = if show_all { species.len() } else { 30.min(species.len()) };
    println!();
    println!("  {:<26} {:>5}  {:>5}  {:>9}  {:>4}  {:>6}", "Species", "Count", "Avg", "Min-Max", "120+", "Aggro");
    for s in species.iter().take(limit) {
        let name = s["species"].as_str().unwrap_or("");
        let cnt = s["count"].as_u64().unwrap_or(0);
        let a = s["avg_level"].as_f64().unwrap_or(0.0);
        let mn = s["min_level"].as_i64().unwrap_or(0);
        let mx = s["max_level"].as_i64().unwrap_or(0);
        let h = s["level_120_plus"].as_u64().unwrap_or(0);
        let ap = s["aggressive_pct"].as_f64().unwrap_or(0.0);
        let range = format!("{mn}-{mx}");
        println!("  {:<26} {:>5}  {:>5.1}  {:>9}  {:>4}  {:>5.0}%", name, cnt, a, range, h, ap);
    }
    if species.len() > limit {
        println!("  … {} more species (pass --all to show all)", species.len() - limit);
    }

    let zones = d["zones"].as_array().cloned().unwrap_or_default();
    let notable: Vec<&Value> = if show_all {
        zones.iter().filter(|z| z["enabled"] == true).collect()
    } else {
        zones
            .iter()
            .filter(|z| {
                z["enabled"] == true
                    && (z["below_normal"] == true
                        || z["spawns_5m"].as_u64().unwrap_or(0) > 0
                        || z["deaths_5m"].as_u64().unwrap_or(0) > 0)
            })
            .take(40)
            .collect()
    };
    println!();
    println!(
        "  Spawn zones ({}):",
        if show_all { "all active" } else { "below normal or with recent spawns/deaths" }
    );
    if notable.is_empty() {
        println!("    none below normal and no spawns/deaths recorded yet");
    } else {
        println!("  {:<36} {:<20} {:>9}  {:>5}  {:>9}  {:>5}", "Zone", "Type", "Cur/Des", "Fill", "5m +/-", "Fails");
        for z in notable {
            let name = z["name"].as_str().unwrap_or("");
            let ctr = z["container"].as_str().unwrap_or("");
            let cur = z["current"].as_i64().unwrap_or(0);
            let des = z["desired"].as_i64().unwrap_or(0);
            let fill = z["fill_pct"].as_f64().unwrap_or(0.0);
            let sp = z["spawns_5m"].as_u64().unwrap_or(0);
            let dt = z["deaths_5m"].as_u64().unwrap_or(0);
            let fail = z["num_spawn_failures"].as_i64().unwrap_or(0);
            let cd = format!("{cur}/{des}");
            let sd = format!("+{sp}/-{dt}");
            let flag = if z["below_normal"] == true { " !" } else { "" };
            println!("  {:<36} {:<20} {:>9}  {:>4.0}%  {:>9}  {:>5}{flag}", name, ctr, cd, fill, sd, fail);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;

    #[derive(Clone, Copy)]
    enum SseMode {
        ChunkedEventsThenFinish,
        ChunkedZeroKeepOpen,
        SilentStall,
        EarlyDropThenReconnect,
    }

    fn spawn_mock_panel(mode: SseMode, ok_result: bool) -> (Panel, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let status_calls = Arc::new(AtomicUsize::new(0));
        let sse_calls = Arc::new(AtomicUsize::new(0));
        let status_calls2 = Arc::clone(&status_calls);
        let sse_calls2 = Arc::clone(&sse_calls);
        listener.set_nonblocking(true).unwrap();

        let h = std::thread::spawn(move || {
            let mut open_streams: Vec<TcpStream> = Vec::new();
            while !stop2.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut req_line = String::new();
                        let mut br = BufReader::new(stream.try_clone().unwrap());
                        if br.read_line(&mut req_line).is_err() {
                            continue;
                        }
                        loop {
                            let mut hdr = String::new();
                            match br.read_line(&mut hdr) {
                                Ok(0) | Err(_) => break,
                                Ok(_) if hdr == "\r\n" || hdr == "\n" => break,
                                Ok(_) => {}
                            }
                        }
                        if req_line.starts_with("GET /api/status ") {
                            let n = status_calls2.fetch_add(1, Ordering::SeqCst) + 1;
                            let done = n >= 3;
                            let body = json!({
                                "jobs": [{
                                    "id": 7,
                                    "name": "handover Gen2",
                                    "running": !done,
                                    "ok": if done { json!(ok_result) } else { Value::Null },
                                    "log": if done { vec!["step 1", "handover complete"] } else { vec!["step 1"] }
                                }]
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else if req_line.starts_with("GET /api/events ") {
                            let sc = sse_calls2.fetch_add(1, Ordering::SeqCst);
                            let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
                            let _ = stream.write_all(head.as_bytes());
                            match mode {
                                SseMode::ChunkedEventsThenFinish => {
                                    let ev = "event: status\ndata: 1\n\n";
                                    let chunk = format!("{:x}\r\n{ev}\r\n", ev.len());
                                    let _ = stream.write_all(chunk.as_bytes());
                                    let _ = stream.flush();
                                    open_streams.push(stream);
                                }
                                SseMode::ChunkedZeroKeepOpen => {
                                    // Sends chunked EOF `0\r\n\r\n` but intentionally keeps socket open!
                                    let _ = stream.write_all(b"0\r\n\r\n");
                                    let _ = stream.flush();
                                    open_streams.push(stream);
                                }
                                SseMode::SilentStall => {
                                    // Sends headers and never sends any data (simulates silent/ping-only stall).
                                    let _ = stream.write_all(b"9\r\n: ping\n\n\r\n");
                                    let _ = stream.flush();
                                    open_streams.push(stream);
                                }
                                SseMode::EarlyDropThenReconnect => {
                                    if sc == 0 {
                                        // Drop immediately on first connect; succeed on reconnect.
                                        drop(stream);
                                    } else {
                                        let ev = "event: status\ndata: 1\n\n";
                                        let chunk = format!("{:x}\r\n{ev}\r\n", ev.len());
                                        let _ = stream.write_all(chunk.as_bytes());
                                        let _ = stream.flush();
                                        open_streams.push(stream);
                                    }
                                }
                            }
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            drop(open_streams);
        });
        let panel = Panel { token: "tok".into(), listen: addr.to_string(), ark_dir: std::env::temp_dir() };
        (panel, stop, h)
    }

    #[test]
    fn follow_completes_on_chunked_sse_events_and_propagates_job_failure() {
        let (p, stop, h) = spawn_mock_panel(SseMode::ChunkedEventsThenFinish, true);
        let t0 = Instant::now();
        p.follow_with_timeouts(json!({ "job": 7 }), Duration::from_millis(100), Duration::from_millis(20)).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(2));
        stop.store(true, Ordering::Relaxed);
        h.join().unwrap();

        let (p2, stop2, h2) = spawn_mock_panel(SseMode::ChunkedEventsThenFinish, false);
        let err = p2
            .follow_with_timeouts(json!({ "job": 7 }), Duration::from_millis(100), Duration::from_millis(20))
            .unwrap_err();
        assert!(err.contains("handover Gen2 failed"), "{err}");
        stop2.store(true, Ordering::Relaxed);
        h2.join().unwrap();
    }

    #[test]
    fn follow_never_hangs_on_chunked_eof_keepopen_silent_stall_or_early_drop() {
        for mode in [SseMode::ChunkedZeroKeepOpen, SseMode::SilentStall, SseMode::EarlyDropThenReconnect] {
            let (p, stop, h) = spawn_mock_panel(mode, true);
            let t0 = Instant::now();
            p.follow_with_timeouts(json!({ "job": 7 }), Duration::from_millis(60), Duration::from_millis(15)).unwrap();
            assert!(t0.elapsed() < Duration::from_secs(2), "follow hung or stalled too long: {:?}", t0.elapsed());
            stop.store(true, Ordering::Relaxed);
            h.join().unwrap();
        }
    }

    #[test]
    fn builds_vigilctl_command_with_default_and_explicit_config() {
        let root = Path::new("/srv/ark");
        let (bin, argv) = build_vigilctl_command(root, &["status"]);
        assert_eq!(bin, PathBuf::from("/srv/ark/vigil/bin/vigilctl"));
        assert_eq!(argv, vec!["--config", "/srv/ark/vigil/vigil.json", "status"]);

        let (_, argv_help) = build_vigilctl_command(root, &[]);
        assert_eq!(argv_help, vec!["--config", "/srv/ark/vigil/vigil.json", "--help"]);

        let (_, argv_players) = build_vigilctl_command(root, &["players", "--server", "ark/TheIsland", "--json"]);
        assert_eq!(
            argv_players,
            vec!["--config", "/srv/ark/vigil/vigil.json", "players", "--server", "ark/TheIsland", "--json"]
        );

        let (_, argv_custom) = build_vigilctl_command(root, &["--config", "/tmp/other.json", "status"]);
        assert_eq!(argv_custom, vec!["--config", "/tmp/other.json", "status"]);
    }
}
