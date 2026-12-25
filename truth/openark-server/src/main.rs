//! Replays every recorded stock session into one server build and counts the recorded features it matches.
//!
//! A pack is `world/` (the save every session started from) and `sessions/<name>/{stock.jsonl,net-layout.txt}`: the raw
//! packets of the real game on the real server. The truth is decoded from those packets on every run; nothing is precomputed.
mod features;
mod strip;
use ark_server_net::wire_proxy::{VecWireSink, WireDir, WireEvent, WireValue, gameplay, redecode_with_layout};
use features::{Feature, Session, score};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const USAGE: &str = "openark-server-truth score --pack <dir> --server <blood-ark-server> --content <dir with ShooterGame/Content> [--out <result.json>] [--why <text>]
openark-server-truth check --pack <dir>    the recorder's: stock scored against itself must match everything
openark-server-truth show <stock.jsonl> [<net-layout.txt>]    prints every message of a recording, one a line
openark-server-truth cut <stock.jsonl> <seconds of play> <out.jsonl>    the recorder's: keeps the play, drops the idle tail
openark-server-truth strip <pack> <names.txt> <out>    the recorder's: the same pack with every listed name and address replaced";

type Res<T> = Result<T, String>;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.first().map(String::as_str) {
        Some("score") => run(&args[1..]),
        Some("check") if args.len() == 3 => check(Path::new(&args[2])),
        Some("show") if matches!(args.len(), 2 | 3) => show(&args[1], args.get(2)),
        Some("cut") if args.len() == 4 => cut(&args[1], &args[2], &args[3]),
        Some("strip") if args.len() == 4 => strip::strip(Path::new(&args[1]), Path::new(&args[2]), Path::new(&args[3])),
        _ => Err(format!("usage:\n{USAGE}")),
    };
    if let Err(e) = done {
        eprintln!("truth: {e}");
        std::process::exit(2);
    }
}

fn read(p: &Path) -> Res<String> {
    std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
}

fn run(args: &[String]) -> Res<()> {
    let flag = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).cloned();
    let need = |n: &str| flag(n).ok_or_else(|| format!("{n} is missing\n{USAGE}"));
    let (pack, server, content) = (PathBuf::from(need("--pack")?), need("--server")?, need("--content")?);
    let t0 = Instant::now();
    let names = names(&pack)?;
    let sessions = play(&pack, &names, &server, &content)?;
    let result = score(&sessions);
    let matched = result.iter().filter(|f| f.why.is_none()).count();
    if let Some(text) = flag("--why") {
        for f in result.iter().filter(|f| f.name.contains(&text)) {
            match &f.why {
                None => println!("match  {}", f.name),
                Some(w) => println!("DIFFER {}: {w}", f.name),
            }
        }
    }
    if let Some(out) = flag("--out") {
        std::fs::write(&out, json(matched, &result)).map_err(|e| format!("{out}: {e}"))?;
    }
    for s in &sessions {
        eprintln!("{}: {}", s.name, s.note);
    }
    println!("ARK server: {matched} of {} recorded features match ({:.1} s)", result.len(), t0.elapsed().as_secs_f64());
    Ok(())
}

fn names(pack: &Path) -> Res<Vec<String>> {
    let list = std::fs::read_dir(pack.join("sessions")).map_err(|e| format!("no sessions in {}: {e}", pack.display()))?;
    let mut names: Vec<String> = list.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
    names.sort();
    if names.is_empty() { Err("the pack holds no sessions".into()) } else { Ok(names) }
}

/// A rule the real game itself breaks is a broken rule.
fn check(pack: &Path) -> Res<()> {
    let both = |n: String| -> Res<Session> {
        let stock = recorded(pack, &n)?;
        Ok(Session { name: n, ours: stock.clone(), stock, unsent: None, note: String::new() })
    };
    let sessions: Vec<Session> = names(pack)?.into_iter().map(both).collect::<Res<_>>()?;
    let result = score(&sessions);
    let bad: Vec<String> = result.iter().filter_map(|f| f.why.as_ref().map(|w| format!("{}: {w}", f.name))).collect();
    println!("stock against itself: {} of {} recorded features match", result.len() - bad.len(), result.len());
    if bad.is_empty() { Ok(()) } else { Err(bad.join("\n")) }
}

fn json(matched: usize, result: &[Feature]) -> String {
    let quote = |s: &str| {
        let s = s.replace('\\', "\\\\").replace('"', "\\\"").replace(|c: char| c.is_control(), " ");
        format!("\"{s}\"")
    };
    let rows: Vec<String> = result
        .iter()
        .map(|f| format!("{}: {}", quote(&f.name), f.why.as_ref().map_or("null".into(), |w| quote(w))))
        .collect();
    format!("{{\"matched\": {matched}, \"total\": {}, \"features\": {{\n{}\n}}}}\n", result.len(), rows.join(",\n"))
}

/// A copy of the world, and of the survivors for each session to save over.
fn stage(pack: &Path, work: &Path, sessions: usize) -> std::io::Result<std::fs::File> {
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(work.join("cluster"))?;
    std::fs::create_dir_all(work.join("save"))?;
    for f in std::fs::read_dir(pack.join("world"))? {
        let f = f?;
        std::fs::copy(f.path(), work.join("save").join(f.file_name()))?;
        if f.path().extension().is_some_and(|e| e == "ark") {
            continue;
        }
        for k in 0..sessions {
            let own = work.join("save").join(format!("session-{k}"));
            std::fs::create_dir_all(&own)?;
            std::fs::copy(f.path(), own.join(f.file_name()))?;
        }
    }
    // The real server ran with these, in ARK's own files and at ARK's own place under the save folder.
    let settings = work.join("save/Config/LinuxServer");
    std::fs::create_dir_all(&settings)?;
    for f in ["Game.ini", "GameUserSettings.ini"] {
        std::fs::copy(pack.join("settings").join(f), settings.join(f))?;
    }
    std::fs::File::create(work.join("server.log"))
}

/// Every recorded session at once, each in its own copy of the world the recording started from.
fn play(pack: &Path, names: &[String], server: &str, content: &str) -> Res<Vec<Session>> {
    let work = std::env::temp_dir().join(format!("openark-truth-{}", std::process::id()));
    let log = stage(pack, &work, names.len()).map_err(|e| format!("{}: {e}", work.display()))?;
    // The mods the recordings were made with, in their load order.
    let mods = read(&pack.join("mods.txt"))?;
    let mut c = Command::new(server);
    c.args(["serve", "--map", "TheIsland", "--cluster-id", "truth", "--map-dir", content, "--game-port", "0", "--query-port", "0"]);
    c.args(["--mods", mods.trim()]);
    c.arg("--replay-net").arg(format!("sessions:{}", names.len()));
    c.arg("--save-dir").arg(work.join("save")).arg("--cluster-dir").arg(work.join("cluster"));
    let done = std::thread::scope(|s| {
        // The stock side is decoded while the server starts.
        let stock: Vec<_> = names.iter().map(|n| s.spawn(move || recorded(pack, n))).collect();
        let t = Instant::now();
        let (up, at) = gameplay::clock::Server::start(c, names.len(), log)?;
        let boot = t.elapsed();
        let runs: Vec<_> = names.iter().zip(at).map(|(n, at)| s.spawn(move || ours(pack, n, at))).collect();
        let ours: Vec<_> = runs.into_iter().map(|r| r.join().map_err(|_| "a replay crashed".to_string())?).collect::<Res<_>>()?;
        drop(up);
        eprintln!("server start {:.1} s", boot.as_secs_f64());
        let stock = stock.into_iter().map(|r| r.join().map_err(|_| "the decoder crashed".to_string())?);
        names.iter().zip(ours).zip(stock).map(|((name, (ours, unsent, note)), stock)| {
            Ok(Session { name: name.clone(), stock: stock?, ours, unsent, note })
        }).collect()
    });
    if std::env::var_os("TRUTH_KEEP").is_none() {
        let _ = std::fs::remove_dir_all(&work);
    }
    done
}

fn recorded(pack: &Path, name: &str) -> Res<Vec<WireEvent>> {
    let dir = pack.join("sessions").join(name);
    Ok(redecode_with_layout(&read(&dir.join("stock.jsonl"))?, false, Some(&read(&dir.join("net-layout.txt"))?))?.1)
}

/// What the server under test sent for one recording's requests, why the replay stopped early, and how long it took.
fn ours(pack: &Path, name: &str, at: gameplay::clock::Session) -> Res<(Vec<WireEvent>, Option<String>, String)> {
    let raw = read(&pack.join("sessions").join(name).join("stock.jsonl"))?;
    let t = Instant::now();
    gameplay::clock::start(at)?;
    let sink = VecWireSink::new();
    let sent = gameplay::replay_gameplay(&raw, std::net::SocketAddr::from(([127, 0, 0, 1], at.game)), &*sink, false, true);
    let ticks = gameplay::clock::stop();
    let how = match &sent {
        Ok(n) => format!("all {n} requests sent"),
        Err(e) => e.clone(),
    };
    let note = format!("replay {:.1} s ({:.1} s in the server), {how}", t.elapsed().as_secs_f64(), ticks.as_secs_f64());
    Ok((sink.snapshot(), sent.err(), note))
}

fn show(from: &str, layout: Option<&String>) -> Res<()> {
    let layout = layout.map(|l| read(Path::new(l))).transpose()?;
    let (_, events) = redecode_with_layout(&read(Path::new(from))?, false, layout.as_deref())?;
    let first = events.first().map_or(0, |e| e.t_ms);
    let list = |v: &[(String, WireValue)]| v.iter().map(|(k, v)| format!("{k}={}", v.display_short())).collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for e in &events {
        let class = e.class.as_deref().or(e.actor.as_deref()).unwrap_or("-");
        let (name, detail, guid) = (e.name.as_deref().unwrap_or(""), e.detail.as_deref().unwrap_or(""), e.guid.unwrap_or(0));
        let dir = if e.dir == WireDir::C2S { "asks" } else { "says" };
        out += &format!("{:>8} {dir} {} {class}#{guid} {name} {detail} {} {}\n", e.t_ms - first, e.kind, list(&e.props), list(&e.args));
    }
    print!("{out}");
    Ok(())
}

fn cut(from: &str, secs: &str, to: &str) -> Res<()> {
    let raw = read(Path::new(from))?;
    let secs: u64 = secs.parse().map_err(|_| "seconds must be a number")?;
    let (_, events) = redecode_with_layout(&raw, false, None)?;
    let first = events.iter().find(|e| e.kind == "rpc" && e.dir == WireDir::C2S).ok_or("no play in it")?.t_ms;
    let at = |l: &str| {
        let r = l.split_once("\"t_ms\":")?.1;
        r[..r.find(|c: char| !c.is_ascii_digit()).unwrap_or(r.len())].parse::<u64>().ok()
    };
    let kept: Vec<&str> = raw
        .lines()
        .filter(|l| l.contains("\"kind\":\"datagram\"") && at(l).is_some_and(|t| t <= first + secs * 1000))
        .collect();
    std::fs::write(to, kept.join("\n") + "\n").map_err(|e| format!("{to}: {e}"))
}
