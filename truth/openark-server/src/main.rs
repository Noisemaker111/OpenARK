//! Replays every recorded stock session into one server build and counts the recorded features it matches.
//!
//! A pack is `world/` (the save a session started from, or the `worlds/<w>/` its `world.txt` names) and
//! `sessions/<name>/{stock.jsonl,net-layout.txt}`: the raw
//! packets of the real game on the real server. The truth is decoded from those packets on every run; nothing is precomputed.
mod fakes;
mod features;
mod hungry;
mod strip;
use ark_server_net::wire_proxy::{VecWireSink, WireDir, WireEvent, WireValue, gameplay, redecode_with_layout, score_with};
use features::{Feature, Session, score};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

const USAGE: &str = "openark-server-truth score --pack <dir> --server <blood-ark-server> --content <dir with ShooterGame/Content> [--content-hash <hash>] [--out <result.json>] [--why <text>] [--only <recording>,...]
openark-server-truth check --pack <dir> --content <dir>    the recorder's: stock against itself must match everything, and no fake server may
openark-server-truth content <dir>    one hash over every byte of the game files
openark-server-truth show <stock.jsonl> [<net-layout.txt>]    prints every message of a recording, one a line
openark-server-truth cut <stock.jsonl> <seconds of play> <out.jsonl>    the recorder's: keeps the play, drops the idle tail
openark-server-truth learn <layouts.txt> <net-layout.txt>...    the recorder's: keeps what these say of classes the first knows nothing of
openark-server-truth strip <pack> <names.txt> <out>    the recorder's: the same pack with every listed name and address replaced
openark-server-truth hungry <in.ark> <DinoID1:DinoID2> <food> <out.ark>    the recorder's: a world where that wild creature has only this much food in it";

/// How often a session had to be played again because this machine lost some of it.
static AGAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

type Res<T> = Result<T, String>;

fn main() {
    // Whoever asked for this may be stopped at a time limit, and then nobody reads the answer. The servers end with it.
    #[cfg(unix)]
    std::thread::spawn(|| {
        let asked_by = std::os::unix::process::parent_id();
        while std::os::unix::process::parent_id() == asked_by { std::thread::sleep(std::time::Duration::from_secs(1)); }
        std::process::exit(2);
    });
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.first().map(String::as_str) {
        Some("score") => run(&args[1..]),
        Some("check") if args.len() == 5 => check(Path::new(&args[2]), Path::new(&args[4])),
        Some("content") if args.len() == 2 => content_hash(Path::new(&args[1])).map(|h| println!("{h}")),
        Some("show") if matches!(args.len(), 2 | 3) => show(&args[1], args.get(2)),
        Some("cut") if args.len() == 4 => cut(&args[1], &args[2], &args[3]),
        Some("hungry") if args.len() == 5 => args[3].parse().map_err(|e| format!("{}: {e}", args[3])).and_then(|food| hungry::hungry(Path::new(&args[1]), &args[2], food, Path::new(&args[4]))).map(|said| println!("{said}")),
        Some("learn") if args.len() >= 3 => learn(Path::new(&args[1]), &args[2..]),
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
            return Err(format!("REFUSED: the game files in {content} are not the ones the pack names"));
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
    let again = AGAIN.load(std::sync::atomic::Ordering::Relaxed);
    println!("ARK server: {matched} of {} recorded features match ({:.1} s, {again} sessions played again)", result.len(), t0.elapsed().as_secs_f64());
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
    let mut s = Session::new(name.into(), world_of(pack, name)?.display().to_string(), stock.clone(), stock);
    s.note = "not played".into();
    Ok(s)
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
    std::fs::create_dir_all(work.join("save"))?;
    for f in std::fs::read_dir(world)? {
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

/// The session a session carries on from, and whether the server went on running in between: `save-take1`, whose server saved, stopped and
/// started again from its own save; or `rejoin-take1` and `same server`, where only the player was away.
fn before(pack: &Path, name: &str) -> Option<(String, bool)> {
    let said = std::fs::read_to_string(pack.join("sessions").join(name).join("after.txt")).ok()?;
    let mut lines = said.lines().map(str::trim);
    Some((lines.next()?.to_string(), lines.next() == Some("same server")))
}

/// Where a session started: the pack's world, the one it names, or what the session before it left behind.
fn world_of(pack: &Path, name: &str) -> Res<PathBuf> {
    if let Some((first, _)) = before(pack, name) {
        // Takes of one scene are compared with each other, so they share a name for it.
        return Ok(world_of(pack, &first)?.join(format!("after-{}", first.split("-take").next().unwrap_or(&first))));
    }
    let named = pack.join("sessions").join(name).join("world.txt");
    if !named.exists() { return Ok(pack.join("world")); }
    Ok(pack.join("worlds").join(read(&named)?.trim()))
}

/// What a server holds at most while it plays `FEW` sessions, two at a time, KiB, and what the scorer holds beside them all. Measured on a
/// full score; one that is started again after the first is gone holds 2 GB.
const SERVER_KIB: u64 = 3_600_000;
const SCORER_KIB: u64 = 2_200_000;
/// A server keeps some of the memory of every session it has played, so each plays this many and the next one starts empty, which takes
/// it 7 s.
const FEW: usize = 6;

/// How many worlds' servers, and how many sessions in all, this machine has the cores and the memory for. Always one of each: a small
/// machine is better slow than out of memory.
fn at_once(worlds: usize) -> (usize, usize) {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let free = std::fs::read_to_string("/proc/meminfo").ok().and_then(|m| m.lines().find_map(|l| l.strip_prefix("MemAvailable:")?.trim().strip_suffix(" kB")?.parse::<u64>().ok()));
    let group = std::fs::read_to_string("/proc/self/cgroup").ok().and_then(|g| room(Path::new("/sys/fs/cgroup"), g.lines().find_map(|l| l.strip_prefix("0::/"))?));
    let Some(kib) = free.into_iter().chain(group).min() else { return (worlds, cores) };
    let open = ((kib.saturating_sub(SCORER_KIB) / SERVER_KIB) as usize).clamp(1, worlds);
    (open, cores.min(2 * open))
}

/// The memory this process may still take before a limit set on it or on a group it is in is reached, KiB. A container's /proc/meminfo
/// is its host's, and the kernel kills what goes over the container's own limit. File cache counts as free: it is given up when asked for.
fn room(root: &Path, group: &str) -> Option<u64> {
    let number = |f: PathBuf| std::fs::read_to_string(f).ok()?.trim().parse::<u64>().ok();
    root.join(group).ancestors().take_while(|d| d.starts_with(root)).filter_map(|d| {
        let (max, used) = (number(d.join("memory.max"))?, number(d.join("memory.current"))?);
        let stat = std::fs::read_to_string(d.join("memory.stat")).unwrap_or_default();
        let cache: u64 = stat.lines().filter_map(|l| l.split_once(' ')).filter(|(n, _)| ["active_file", "inactive_file"].contains(n)).filter_map(|(_, v)| v.parse::<u64>().ok()).sum();
        Some(max.saturating_sub(used.saturating_sub(cache)) / 1024)
    }).min()
}

/// Every recorded session, with a server for every few that started from one world, as many at once as there is memory for.
fn play(pack: &Path, names: &[String], server: &str, content: &str) -> Res<Vec<Session>> {
    let mut worlds = std::collections::BTreeMap::<PathBuf, Vec<String>>::new();
    // A session that carries on is played after the one before it, asked for or not.
    let firsts: std::collections::BTreeSet<String> = names.iter().map(|n| before(pack, n).map_or_else(|| n.clone(), |(first, _)| first)).collect();
    for n in firsts {
        worlds.entry(world_of(pack, &n)?).or_default().push(n);
    }
    let (open, sessions) = at_once(worlds.len());
    let worlds: Vec<(&PathBuf, Vec<String>)> = worlds.iter().flat_map(|(world, names)| {
        // Dealt out like cards, so two takes that both have their server start again are not on one.
        let parts = names.len().div_ceil(FEW);
        (0..parts).map(move |k| (world, names.iter().skip(k).step_by(parts).cloned().collect()))
    }).collect();
    SESSIONS.store(sessions, std::sync::atomic::Ordering::Relaxed);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let some = || -> Res<Vec<Session>> {
        let mut played = Vec::new();
        loop {
            let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let Some((world, names)) = worlds.get(k) else { return Ok(played) };
            played.extend(play_in(pack, world, (k, 1), names, server, content)?);
        }
    };
    let mut all: Vec<Session> = std::thread::scope(|s| {
        let runs: Vec<_> = (0..open).map(|_| s.spawn(some)).collect();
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
    c.arg("--save-dir").arg(work.join("save"));
    Ok(c)
}

/// Leave to play. As many sessions play at once as this machine has cores and memory for (`at_once`). The longest go first, so that none of them is what everything waits for at the end.
struct Turn;

/// How many are playing, and how long and which each of the waiting is.
static TURNS: std::sync::Mutex<(usize, std::collections::BTreeSet<(u64, String)>)> = std::sync::Mutex::new((0, std::collections::BTreeSet::new()));
static SESSIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
static TURN_OVER: std::sync::Condvar = std::sync::Condvar::new();

impl Turn {
    fn wait(long: u64, name: &str) -> Turn {
        let at_once = SESSIONS.load(std::sync::atomic::Ordering::Relaxed);
        let me = (long, name.to_string());
        let mut turns = TURNS.lock().expect("no session panics while it waits");
        turns.1.insert(me.clone());
        TURN_OVER.notify_all();
        while turns.0 >= at_once || turns.1.last() != Some(&me) { turns = TURN_OVER.wait(turns).expect("no session panics while it waits"); }
        turns.1.remove(&me);
        turns.0 += 1;
        TURN_OVER.notify_all();
        Turn
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        TURNS.lock().expect("no session panics while it waits").0 -= 1;
        TURN_OVER.notify_all();
    }
}

/// Tells the server a session is over, so it lets go of that session's world.
fn over(at: gameplay::clock::Session) {
    let _ = std::net::UdpSocket::bind("127.0.0.1:0").and_then(|s| s.send_to(&[], ("127.0.0.1", at.clock)));
}

/// What the server said for one session, why the replay stopped early, and how it went.
type Said = (Vec<WireEvent>, Option<String>, String);
/// A session played, with its recording.
type Played = (String, Said, Vec<WireEvent>);

/// A server that ended by itself is named, with how. Killed from outside, as by a machine out of memory, it says nothing of the build and
/// nothing is scored; one that crashed has lost what its sessions had left to show.
fn ended(up: &mut gameplay::clock::Server, of: &str) -> Res<()> {
    use std::os::unix::process::ExitStatusExt;
    let Some(how) = up.died() else { return Ok(()) };
    if how.signal() == Some(9) { return Err(format!("not scored: the server of {of} was killed ({how}), most likely because this machine ran out of memory")) }
    eprintln!("the server of {of} died: {how}");
    Ok(())
}

/// Has a session's server save (`save` on the clock socket, answered `[saved]` once `TheIsland.ark` and the survivor's files are in the
/// session's folder), and lets go of the session. False when it did not.
fn saved(folder: &Path, at: gameplay::clock::Session) -> bool {
    let ask = || -> std::io::Result<bool> {
        let s = std::net::UdpSocket::bind("127.0.0.1:0")?;
        s.connect(("127.0.0.1", at.clock))?;
        s.set_read_timeout(Some(std::time::Duration::from_secs(60)))?;
        s.send(b"save")?;
        let mut said = [0; 16];
        let n = s.recv(&mut said)?;
        Ok(&said[..n] == b"[saved]")
    };
    let done = ask().unwrap_or(false) && folder.join("TheIsland.ark").is_file();
    if done { over(at); }
    done
}

/// The session after another whose server was started again: a new one starts from the folder the first has `saved` and nothing else.
fn restarted(pack: &Path, name: &str, folder: &Path, saved: bool, stock: &[WireEvent], server: &str, content: &str) -> Res<Said> {
    if !saved {
        return Ok((Vec::new(), Some("the server did not save".into()), "the server did not save".into()));
    }
    let work = PathBuf::from(format!("{}-{name}", folder.display()));
    let log = stage(pack, folder, &work, 1).map_err(|e| format!("{}: {e}", work.display()))?;
    let (mut up, at) = gameplay::clock::Server::start(serve(pack, &work, 1, server, content)?, 1, log)?;
    let said = ours(pack, name, stock, at[0], None).map(|(said, _)| said);
    ended(&mut up, name)?;
    drop(up);
    said
}

/// The sessions that started from one world, each in its own copy of it. One that lost packets on this machine is played again: what
/// follows a loss is not what the server does.
fn play_in(pack: &Path, world: &Path, (k, time): (usize, usize), names: &[String], server: &str, content: &str) -> Res<Vec<Session>> {
    let work = std::env::temp_dir().join(format!("openark-truth-{}-{k}-{time}", std::process::id()));
    let log = stage(pack, world, &work, names.len()).map_err(|e| format!("{}: {e}", work.display()))?;
    let c = serve(pack, &work, names.len(), server, content)?;
    let every = crate::names(pack)?;
    let next: Vec<Option<(String, bool)>> = names.iter().map(|n| every.iter().find_map(|a| before(pack, a).filter(|(first, _)| first == n).map(|(_, same)| (a.clone(), same)))).collect();
    let done = std::thread::scope(|s| {
        // The stock side is decoded while the server starts.
        let decode = |n: &str| { let n = n.to_string(); s.spawn(move || recorded(pack, &n)) };
        let stock: Vec<_> = names.iter().zip(&next).map(|(n, next)| (decode(n), next.as_ref().map(|(n, _)| decode(n)))).collect();
        let t = Instant::now();
        let (mut up, at) = gameplay::clock::Server::start(c, names.len(), log)?;
        let boot = t.elapsed();
        let runs: Vec<_> = names.iter().zip(&next).zip(at).zip(stock).enumerate().map(|(k, (((n, next), at), (stock, then)))| {
            let folder = work.join("save").join(format!("session-{k}"));
            s.spawn(move || -> Res<(Vec<Played>, Option<(&String, PathBuf, bool, Vec<WireEvent>)>)> {
                let crashed = |_| "the decoder crashed".to_string();
                let stock = stock.join().map_err(crashed)??;
                let long = |n: &str| std::fs::metadata(pack.join("sessions").join(n).join("stock.jsonl")).map_or(0, |m| m.len());
                let _turn = Turn::wait(long(n) + next.as_ref().map_or(0, |(n, _)| long(n)), n);
                let (said, left) = ours(pack, n, &stock, at, None)?;
                let mut all = vec![(n.clone(), said, stock)];
                let mut later = None;
                if let (Some((then, same)), Some(stock)) = (next, then) {
                    let stock = stock.join().map_err(crashed)??;
                    if *same {
                        let said = ours(pack, then, &stock, at, Some(left))?.0;
                        all.push((then.clone(), said, stock));
                    } else {
                        // Started again once this server is gone: there is memory for one of the two.
                        let saved = saved(&folder, at);
                        later = Some((then, folder, saved, stock));
                    }
                }
                over(at);
                Ok((all, later))
            })
        }).collect();
        // All of them are over before any is asked how it went: a dead server is named before what its death did to one of them.
        let runs: Vec<_> = runs.into_iter().map(|r| r.join().map_err(|_| "a replay crashed".to_string())?).collect();
        ended(&mut up, &format!("{} ({})", world.file_name().unwrap_or_default().to_string_lossy(), names.join(", ")))?;
        drop(up);
        let played: Vec<Vec<Played>> = runs.into_iter().map(|run| {
            let (mut all, later) = run?;
            if let Some((then, folder, saved, stock)) = later {
                let said = restarted(pack, then, &folder, saved, &stock, server, content)?;
                all.push((then.clone(), said, stock));
            }
            Ok(all)
        }).collect::<Res<_>>()?;
        eprintln!("server start {:.1} s", boot.as_secs_f64());
        let (played, lost): (Vec<_>, Vec<_>) = names.iter().zip(played).partition(|(_, of)| !of.iter().any(|(_, (_, unsent, _), _)| unsent.as_ref().is_some_and(|e| e.contains(gameplay::LOST_PACKETS))));
        let again: Vec<String> = lost.into_iter().map(|(name, of)| { eprintln!("{name}: {}; played again", of.iter().map(|(_, (_, _, note), _)| note.as_str()).collect::<Vec<_>>().join("; ")); AGAIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed); name.clone() }).collect();
        if !again.is_empty() && time == 3 {
            return Err(format!("not scored: {} lost packets on this machine three times, which is no word on the server", again.join(", ")));
        }
        let mut all = played.into_iter().flat_map(|(_, of)| of).map(|(name, (ours, unsent, note), stock)| {
            if std::env::var_os("TRUTH_KEEP").is_some() {
                let to = work.join(format!("{name}.txt"));
                std::fs::write(&to, listing(&ours)).map_err(|e| format!("{}: {e}", to.display()))?;
                eprintln!("what the server said: {}", to.display());
            }
            let unread = stock.iter().filter(|e| e.dir == WireDir::C2S && e.kind == "raw_undecoded").count();
            let note = if unread > 0 { format!("{note}; {unread} more could not be read and were not made") } else { note };
            let mut s = Session::new(name.clone(), world_of(pack, &name)?.display().to_string(), stock, ours);
            (s.unsent, s.note) = (unsent, note);
            Ok(s)
        }).collect::<Res<Vec<_>>>()?;
        if !again.is_empty() { all.extend(play_in(pack, world, (k, time + 1), &again, server, content)?); }
        Ok(all)
    });
    if std::env::var_os("TRUTH_KEEP").is_none() {
        let _ = std::fs::remove_dir_all(&work);
    }
    done
}

fn recorded(pack: &Path, name: &str) -> Res<Vec<WireEvent>> {
    let dir = pack.join("sessions").join(name);
    Ok(redecode_with_layout(&read(&dir.join("stock.jsonl"))?, false, Some(&tables(pack, name)?))?.1)
}

/// The class a path in a class dump is about: `/Game/Dinos/Rex.Rex_C` and a call of it, `/Game/Dinos/Rex.Rex_C.Bite`, are Rex_C's.
/// On the wire a class goes by that word alone.
fn class(path: &str) -> &str {
    let last = path.rsplit_once('/').map_or(path, |(_, last)| last);
    last.split('.').nth(1).unwrap_or(last)
}

/// The blocks of a class dump that say what a class or a call holds, each with the class it is about.
fn blocks(text: &str) -> Vec<(&str, String)> {
    let mut all: Vec<(&str, String)> = Vec::new();
    for l in text.lines().filter(|l| !l.is_empty() && !l.starts_with("G\t")) {
        if l.starts_with("N\t") || l.starts_with("L\t") { all.push((class(l.split('\t').nth(1).unwrap_or_default()), String::new())) }
        if let Some((_, b)) = all.last_mut() { *b += l; *b += "\n"; }
    }
    all
}

/// What a dump says each part of a thing is: `StructurePainting1`, a StructurePaintingComponent. A part goes by that name on the wire.
fn parts(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines().filter_map(|l| l.strip_prefix("G\t")).filter_map(|l| {
        let mut of = l.split('\t').skip(2);
        Some((of.next()?.rsplit_once('.')?.1, of.next()?))
    })
}

/// Adds to `layouts.txt` the classes these dumps have and it lacks. The pack keeps what every recording ever made said, so an animal
/// only a replaced recording met can still be read.
fn learn(all: &Path, dumps: &[String]) -> Res<()> {
    let mut text = if all.exists() { read(all)? } else { String::new() };
    let mut have: std::collections::HashSet<String> = blocks(&text).iter().map(|(class, _)| class.to_string()).collect();
    let before = have.len();
    for dump in dumps {
        let dump = read(Path::new(dump))?;
        let more: Vec<_> = blocks(&dump).into_iter().filter(|(class, _)| !have.contains(*class)).collect();
        for (_, block) in &more { text += block; }
        have.extend(more.iter().map(|(class, _)| class.to_string()));
    }
    println!("{} classes known, {} of them new", have.len(), have.len() - before);
    std::fs::write(all, text).map_err(|e| format!("{}: {e}", all.display()))
}

/// What the real server had for every class it replicated in this recording, and after it for the classes only another recording of
/// the same game has, one in the pack or an older one (`layouts.txt`): a build may show a raptor where stock had none in view, and it reads the same there.
fn tables(pack: &Path, name: &str) -> Res<String> {
    static EVERY: std::sync::OnceLock<Res<Vec<String>>> = std::sync::OnceLock::new();
    let of = |n: &str| read(&pack.join("sessions").join(n).join("net-layout.txt"));
    let every = EVERY.get_or_init(|| names(pack)?.iter().map(|n| of(n)).chain([read(&pack.join("layouts.txt"))]).collect()).as_ref().map_err(Clone::clone)?;
    let mut text = of(name)?;
    if !text.ends_with('\n') { text.push('\n') }
    // And for its parts: which class each is, where no two recordings say otherwise.
    let own: std::collections::HashSet<String> = parts(&text).map(|(part, _)| part.to_string()).collect();
    let mut others = std::collections::BTreeMap::<&str, std::collections::BTreeSet<&str>>::new();
    for (part, class) in every.iter().flat_map(|other| parts(other)).filter(|(part, _)| !own.contains(*part)) { others.entry(part).or_default().insert(class); }
    let borrowed: String = others.iter().filter(|(_, of)| of.len() == 1).map(|(part, of)| format!("G\t0\t0\t/Recorded/Elsewhere.{part}\t{}\n", of.iter().next().expect("one class"))).collect();
    let mut have: std::collections::HashSet<String> = blocks(&text).iter().map(|(class, _)| class.to_string()).collect();
    for other in every {
        let more: Vec<_> = blocks(other).into_iter().filter(|(class, _)| !have.contains(*class)).collect();
        for (class, block) in &more {
            have.insert(class.to_string());
            text += block;
        }
    }
    text += &borrowed;
    Ok(text)
}

/// When a recording began, Unix ms, by what the real server told its player the time was.
fn began(stock: &[WireEvent]) -> Res<u64> {
    let first = stock.first().map_or(0, |e| e.t_ms);
    stock.iter().filter(|e| e.dir == WireDir::S2C).find_map(|e| {
        let secs: u64 = e.props.iter().find(|(n, _)| n == "TimeUTC")?.1.display_short().parse().ok()?;
        Some((secs * 1000).saturating_sub(e.t_ms - first))
    }).ok_or_else(|| "the recording never says what time it was".into())
}

/// A socket that holds as much as this machine lets one: a server can say hundreds of packets in one tick.
fn mailbox() -> std::io::Result<std::net::UdpSocket> {
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)?;
    s.set_recv_buffer_size(16 << 20)?;
    s.bind(&std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into())?;
    Ok(s.into())
}

/// Where one session left the server's clock: what it said then, and when the recording says that was, both Unix ms.
#[derive(Clone, Copy)]
struct Left {
    clock: u64,
    recorded: u64,
}

/// What the server under test sent for one recording's requests, and where that left it. `left` is where the session before this one on
/// the same server did: the world goes on for as long as the recorded player was away.
fn ours(pack: &Path, name: &str, stock: &[WireEvent], at: gameplay::clock::Session, left: Option<Left>) -> Res<(Said, Left)> {
    let layout = tables(pack, name)?;
    let t = Instant::now();
    let socket = mailbox().map_err(|e| format!("no socket: {e}"))?;
    let kept = socket.try_clone().map_err(|e| format!("no socket: {e}"))?;
    let start = began(stock)?;
    let mut events = stock.to_vec();
    if let Some(left) = left {
        gameplay::clock::start(at, socket, left.clock)?;
        let back = gameplay::clock::now() + std::time::Duration::from_millis(start.saturating_sub(left.recorded));
        while let Some(away) = back.checked_duration_since(gameplay::clock::now()).filter(|l| !l.is_zero()) { gameplay::clock::advance(away)?; }
        // A new server is run for as long as the player's `StartTime` says the real one had been before they join. This one has been.
        for e in &mut events { e.props.retain(|(n, _)| n != "StartTime"); }
    } else {
        gameplay::clock::start(at, socket, start)?;
    }
    let sink = VecWireSink::new();
    let sent = gameplay::replay_events(events, &layout, std::net::SocketAddr::from(([127, 0, 0, 1], at.game)), &*sink);
    let left = Left { clock: gameplay::clock::ms(), recorded: start + stock.last().zip(stock.first()).map_or(0, |(l, f)| l.t_ms - f.t_ms) };
    let ticks = gameplay::clock::stop();
    // The end of a session has nothing after it to show a loss by, and the word that a tick is done can be lost too.
    let full = gameplay::clock::dropped(&[kept.local_addr().map_or(0, |a| a.port()), at.game, at.clock]);
    let sent = if full > 0 { Err(format!("{} {full} did not fit", gameplay::LOST_PACKETS)) } else { sent };
    let how = match &sent {
        Ok(n) => format!("all {n} requests sent"),
        Err(e) => e.clone(),
    };
    let note = format!("replay {:.1} s ({:.1} s in the server), {how}", t.elapsed().as_secs_f64(), ticks.as_secs_f64());
    Ok(((sink.snapshot(), sent.err(), note), left))
}

fn show(from: &str, layout: Option<&String>) -> Res<()> {
    let layout = layout.map(|l| read(Path::new(l))).transpose()?;
    let (_, events) = redecode_with_layout(&read(Path::new(from))?, false, layout.as_deref())?;
    print!("{}", listing(&events));
    Ok(())
}

/// Every message in full, one a line.
fn listing(events: &[WireEvent]) -> String {
    let first = events.first().map_or(0, |e| e.t_ms);
    let list = |v: &[(String, WireValue)]| v.iter().map(|(k, v)| format!("{k}={}", features::whole(v))).collect::<Vec<_>>().join(" ");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tightest_limit_around_this_process_is_the_one_that_counts() {
        let root = std::env::temp_dir().join(format!("openark-truth-room-{}", std::process::id()));
        let at = |dir: &str, max: &str, used: &str, cache: &str| {
            let d = root.join(dir);
            std::fs::create_dir_all(&d).unwrap();
            for (f, v) in [("memory.max", max), ("memory.current", used), ("memory.stat", cache)] { std::fs::write(d.join(f), v).unwrap(); }
        };
        at("box/job", "max\n", "1048576\n", "");
        assert_eq!(room(&root, "box/job"), None, "no limit anywhere");
        at("box", "8589934592\n", "3221225472\n", "anon 1073741824\nfile 2147483648\ninactive_file 1073741824\nactive_file 1073741824\nshmem 0\n");
        assert_eq!(room(&root, "box/job"), Some(7 * 1024 * 1024));
        // In a container the group is the root itself.
        at("", "2147483648\n", "1073741824\n", "");
        assert_eq!((room(&root, ""), room(&root, "box/job")), (Some(1024 * 1024), Some(1024 * 1024)));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
