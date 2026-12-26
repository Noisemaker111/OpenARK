//! Replays every recorded stock session into one server build and counts the recorded features it matches.
//!
//! A pack is `world/` (the save a session started from, or the `worlds/<w>/` its `world.txt` names) and
//! `sessions/<name>/{stock.jsonl,net-layout.txt}`: the raw
//! packets of the real game on the real server. The truth is decoded from those packets on every run; nothing is precomputed.
#[cfg(target_env = "musl")]
mod alloc;
mod fakes;
mod features;
mod strip;
use ark_server_net::wire_proxy::{VecWireSink, WireDir, WireEvent, WireValue, gameplay, redecode_with_layout, score_with};
use features::{Feature, Session, score};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[cfg(target_env = "musl")]
#[global_allocator]
static MEMORY: alloc::PerThread = alloc::PerThread;

const USAGE: &str = "openark-server-truth score --pack <dir> --server <blood-ark-server> --content <dir with ShooterGame/Content> [--content-hash <hash>] [--out <result.json>] [--why <text>] [--only <recording>,...]
openark-server-truth check --pack <dir> --content <dir>    the recorder's: stock against itself must match everything, and no fake server may
openark-server-truth content <dir>    one hash over every byte of the game files
openark-server-truth show <stock.jsonl> [<net-layout.txt>]    prints every message of a recording, one a line
openark-server-truth cut <stock.jsonl> <seconds of play> <out.jsonl>    the recorder's: keeps the play, drops the idle tail
openark-server-truth strip <pack> <names.txt> <out>    the recorder's: the same pack with every listed name and address replaced";

type Res<T> = Result<T, String>;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.first().map(String::as_str) {
        Some("score") => run(&args[1..]),
        Some("check") if args.len() == 5 => check(Path::new(&args[2]), Path::new(&args[4])),
        Some("content") if args.len() == 2 => content_hash(Path::new(&args[1])).map(|h| println!("{h}")),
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
    // A builder's quick look plays only these; stock stands in for the rest, so every rule still sees all of its takes.
    let only: Option<Vec<String>> = flag("--only").map(|o| o.split(',').map(str::to_string).collect());
    let (names, unplayed): (Vec<String>, Vec<String>) = names.into_iter().partition(|n| only.as_ref().is_none_or(|o| o.contains(n)));
    if names.is_empty() { return Err("no recording has that name".into()); }
    score_with(&Path::new(&content).join("ShooterGame/Content"));
    // Every byte of the game files is checked while the server starts and plays.
    let sessions = std::thread::scope(|s| {
        let hash = flag("--content-hash").map(|want| (want, s.spawn(|| content_hash(Path::new(&content)))));
        let rest: Vec<_> = unplayed.iter().map(|n| s.spawn(|| itself(&pack, n))).collect();
        let sessions = play(&pack, &names, &server, &content).and_then(|mut all| {
            for r in rest { all.push(r.join().map_err(|_| "a recording could not be read")??) }
            all.sort_by(|a, b| a.name.cmp(&b.name));
            Ok(all)
        });
        if let Some((want, hash)) = hash
            && hash.join().map_err(|_| "hashing crashed")?? != want
        {
            return Err(format!("REFUSED: the game files in {content} are not the ones the recorder signed"));
        }
        sessions
    })?;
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

/// Path and contents of every file, whatever order they are found in.
fn content_hash(dir: &Path) -> Res<String> {
    let mut todo = vec![dir.to_path_buf()];
    let mut files = Vec::new();
    while let Some(d) = todo.pop() {
        for f in std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", d.display()))? {
            let f = f.map_err(|e| e.to_string())?;
            if f.file_type().map_err(|e| e.to_string())?.is_dir() { todo.push(f.path()) } else { files.push(f.path()) }
        }
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let some = || -> Res<Vec<String>> {
        let mut out = Vec::new();
        while let Some(f) = files.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
            let name = f.strip_prefix(dir).map_err(|e| e.to_string())?.to_string_lossy().replace('\\', "/");
            let bytes = std::fs::read(f).map_err(|e| format!("{}: {e}", f.display()))?;
            out.push(format!("{name} {:x}", Sha256::digest(&bytes)));
        }
        Ok(out)
    };
    let mut all = std::thread::scope(|s| {
        let runs: Vec<_> = (0..std::thread::available_parallelism().map_or(4, |n| n.get())).map(|_| s.spawn(some)).collect();
        runs.into_iter().map(|r| r.join().map_err(|_| "hashing crashed".to_string())?).collect::<Res<Vec<_>>>()
    })?.concat();
    all.sort();
    Ok(format!("{:x}", Sha256::digest(all.join("\n").as_bytes())))
}

/// A rule the real game itself breaks is a broken rule, and so is one a fake server passes.
fn check(pack: &Path, content: &Path) -> Res<()> {
    score_with(&content.join("ShooterGame/Content"));
    let mut sessions: Vec<Session> = std::thread::scope(|t| {
        let runs: Vec<_> = names(pack)?.into_iter().map(|n| t.spawn(move || itself(pack, &n))).collect();
        runs.into_iter().map(|r| r.join().map_err(|_| "a recording could not be read".to_string())?).collect::<Res<_>>()
    })?;
    let result = score(&sessions);
    let bad: Vec<String> = result.iter().filter_map(|f| f.why.as_ref().map(|w| format!("{}: {w}", f.name))).collect();
    println!("stock against itself: {} of {} recorded features match", result.len() - bad.len(), result.len());
    if !bad.is_empty() { return Err(bad.join("\n")); }
    let chance = chances(&mut sessions);
    if !chance.is_empty() { return Err(chance.join("\n")); }
    let passed = fakes::pass(&mut sessions);
    if passed.is_empty() { Ok(()) } else { Err(passed.join("\n")) }
}

/// What the world shows and says of itself that stock does not do again: each recording stands in for the server in another of its
/// scene, and a feature that fails there is chance, which no rule may ask of a build. What answers the player is left out: they do
/// not press the same keys at the same moment twice, and a build is held to the recording it replays.
fn chances(sessions: &mut [Session]) -> Vec<String> {
    let all: Vec<(String, Vec<_>)> = sessions.iter().map(|s| (features::label(&s.name), s.stock.clone())).collect();
    for (k, s) in sessions.iter_mut().enumerate() {
        let of: Vec<usize> = (0..all.len()).filter(|n| all[*n].0 == all[k].0).collect();
        let me = of.iter().position(|n| *n == k).unwrap_or(0);
        s.ours = all[of[(me + 1) % of.len()]].1.clone();
    }
    let result = score(sessions);
    let world = |f: &&Feature| (f.name.starts_with("shows ") && !f.name.starts_with("shows no ")) || f.name.starts_with("state ");
    let of: Vec<&Feature> = result.iter().filter(world).collect();
    let bad: Vec<String> = of.iter().filter_map(|f| Some(format!("chance, by stock's own recordings: {}: {}", f.name, f.why.as_ref()?))).collect();
    println!("one stock recording for another: {} of {} features of the world match", of.len() - bad.len(), of.len());
    bad
}

/// A recording with the real server on both sides.
fn itself(pack: &Path, name: &str) -> Res<Session> {
    let stock = recorded(pack, name)?;
    Ok(Session { name: name.into(), world: world_of(pack, name)?.display().to_string(), ours: stock.clone(), stock, unsent: None, note: "not played".into() })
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
fn stage(pack: &Path, world: &Path, work: &Path, sessions: usize) -> std::io::Result<std::fs::File> {
    let _ = std::fs::remove_dir_all(work);
    std::fs::create_dir_all(work.join("cluster"))?;
    std::fs::create_dir_all(work.join("save"))?;
    for f in std::fs::read_dir(world)? {
        let f = f?;
        if !f.file_type()?.is_file() { continue; }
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

/// The session a session carries on from: the server saved, stopped, and started again from its own save in between.
fn before(pack: &Path, name: &str) -> Option<String> {
    std::fs::read_to_string(pack.join("sessions").join(name).join("after.txt")).ok().map(|s| s.trim().to_string())
}

/// Where a session started: the pack's world, the one it names, or what the session before it left behind.
fn world_of(pack: &Path, name: &str) -> Res<PathBuf> {
    if let Some(first) = before(pack, name) {
        // Takes of one scene compare with each other, so they share a name for it.
        let scene = first.split("-take").next().unwrap_or(&first);
        return Ok(world_of(pack, &first)?.join(format!("after-{scene}")));
    }
    let named = pack.join("sessions").join(name).join("world.txt");
    if !named.exists() { return Ok(pack.join("world")); }
    Ok(pack.join("worlds").join(read(&named)?.trim()))
}

/// Every recorded session at once, with one server for each world they started from.
fn play(pack: &Path, names: &[String], server: &str, content: &str) -> Res<Vec<Session>> {
    let mut worlds = std::collections::BTreeMap::<PathBuf, Vec<String>>::new();
    // A session that carries on is played by the one before it, asked for or not.
    let firsts: std::collections::BTreeSet<String> = names.iter().map(|n| before(pack, n).unwrap_or_else(|| n.clone())).collect();
    for n in firsts {
        worlds.entry(world_of(pack, &n)?).or_default().push(n);
    }
    let mut all: Vec<Session> = std::thread::scope(|s| {
        let runs: Vec<_> = worlds.iter().enumerate().map(|(k, (world, names))| s.spawn(move || play_in(pack, world, k, names, server, content))).collect();
        runs.into_iter().map(|r| r.join().map_err(|_| "a world crashed".to_string())?).collect::<Res<Vec<_>>>()
    })?.into_iter().flatten().collect();
    all.retain(|s| names.contains(&s.name));
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

/// The server under test, on what `stage` laid out in `work`.
fn serve(pack: &Path, work: &Path, sessions: usize, server: &str, content: &str) -> Res<Command> {
    // The mods the recordings were made with, in their load order.
    let mods = read(&pack.join("mods.txt"))?;
    let mut c = Command::new(server);
    c.args(["serve", "--map", "TheIsland", "--map-dir", content, "--game-port", "0", "--query-port", "0"]);
    c.args(["--mods", mods.trim()]);
    c.arg("--replay-net").arg(format!("sessions:{sessions}"));
    c.arg("--save-dir").arg(work.join("save")).arg("--cluster-dir").arg(work.join("cluster"));
    Ok(c)
}

/// What the server said for one session, why the replay stopped early, and how it went.
type Said = (Vec<WireEvent>, Option<String>, String);

/// The session after another: the server is told to save (`save` on the clock socket, answered `[saved]` once `TheIsland.ark` and the
/// survivor's files are in the session's folder), and a new one starts from that folder and nothing else.
fn restarted(pack: &Path, name: &str, folder: &Path, at: gameplay::clock::Session, server: &str, content: &str) -> Res<Said> {
    let ask = || -> std::io::Result<bool> {
        let s = std::net::UdpSocket::bind("127.0.0.1:0")?;
        s.connect(("127.0.0.1", at.clock))?;
        s.set_read_timeout(Some(std::time::Duration::from_secs(60)))?;
        s.send(b"save")?;
        let mut said = [0; 16];
        let n = s.recv(&mut said)?;
        Ok(&said[..n] == b"[saved]")
    };
    if !ask().unwrap_or(false) || !folder.join("TheIsland.ark").is_file() {
        return Ok((Vec::new(), Some("the server did not save".into()), "the server did not save".into()));
    }
    let work = PathBuf::from(format!("{}-{name}", folder.display()));
    let log = stage(pack, folder, &work, 1).map_err(|e| format!("{}: {e}", work.display()))?;
    let (up, at) = gameplay::clock::Server::start(serve(pack, &work, 1, server, content)?, 1, log)?;
    let said = ours(pack, name, at[0]);
    drop(up);
    said
}

/// The sessions that started from one world, each in its own copy of it.
fn play_in(pack: &Path, world: &Path, k: usize, names: &[String], server: &str, content: &str) -> Res<Vec<Session>> {
    let work = std::env::temp_dir().join(format!("openark-truth-{}-{k}", std::process::id()));
    let log = stage(pack, world, &work, names.len()).map_err(|e| format!("{}: {e}", work.display()))?;
    let c = serve(pack, &work, names.len(), server, content)?;
    let all = crate::names(pack)?;
    let next: Vec<Option<String>> = names.iter().map(|n| all.iter().find(|a| before(pack, a).as_ref() == Some(n)).cloned()).collect();
    let done = std::thread::scope(|s| {
        // The stock side is decoded while the server starts.
        let every: Vec<&String> = names.iter().chain(next.iter().flatten()).collect();
        let stock: Vec<_> = every.iter().map(|&n| s.spawn(move || recorded(pack, n))).collect();
        let t = Instant::now();
        let (up, at) = gameplay::clock::Server::start(c, names.len(), log)?;
        let boot = t.elapsed();
        let runs: Vec<_> = names.iter().zip(&next).zip(at).enumerate().map(|(k, ((n, next), at))| {
            let folder = work.join("save").join(format!("session-{k}"));
            s.spawn(move || -> Res<(Said, Option<Said>)> {
                let first = ours(pack, n, at)?;
                Ok((first, next.as_ref().map(|a| restarted(pack, a, &folder, at, server, content)).transpose()?))
            })
        }).collect();
        let played = runs.into_iter().map(|r| r.join().map_err(|_| "a replay crashed".to_string())?).collect::<Res<Vec<_>>>()?;
        drop(up);
        eprintln!("server start {:.1} s", boot.as_secs_f64());
        let (firsts, thens): (Vec<_>, Vec<_>) = played.into_iter().unzip();
        let stock = stock.into_iter().map(|r| r.join().map_err(|_| "the decoder crashed".to_string())?);
        every.into_iter().zip(firsts.into_iter().chain(thens.into_iter().flatten())).zip(stock).map(|((name, (ours, unsent, note)), stock)| {
            if std::env::var_os("TRUTH_KEEP").is_some() {
                let to = work.join(format!("{name}.txt"));
                std::fs::write(&to, listing(&ours)).map_err(|e| format!("{}: {e}", to.display()))?;
                eprintln!("what the server said: {}", to.display());
            }
            Ok(Session { name: name.clone(), world: world_of(pack, name)?.display().to_string(), stock: stock?, ours, unsent, note })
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

/// What the server under test sent for one recording's requests.
fn ours(pack: &Path, name: &str, at: gameplay::clock::Session) -> Res<Said> {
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
    print!("{}", listing(&events));
    Ok(())
}

/// Every message, one a line.
fn listing(events: &[WireEvent]) -> String {
    let first = events.first().map_or(0, |e| e.t_ms);
    let list = |v: &[(String, WireValue)]| v.iter().map(|(k, v)| format!("{k}={}", v.display_short())).collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for e in events {
        let class = e.class.as_deref().or(e.actor.as_deref()).unwrap_or("-");
        let (name, detail, guid) = (e.name.as_deref().or(e.error.as_deref()).unwrap_or(""), e.detail.as_deref().unwrap_or(""), e.guid.unwrap_or(0));
        let dir = if e.dir == WireDir::C2S { "asks" } else { "says" };
        out += &format!("{:>8} {dir} {} {class}#{guid} {name} {detail} {} {}\n", e.t_ms - first, e.kind, list(&e.props), list(&e.args));
    }
    out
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
