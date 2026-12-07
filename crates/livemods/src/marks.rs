//! Shared waypoints and pings: one list per map that every player with the DLL sees on
//! screen and on the in-game map.
//!
//! Placing, from any client (chat, so it works with or without the DLL):
//!   `/wp <name>`       a waypoint where you stand; same name again moves it
//!   `/wp del <name>`   removes it (also `/unwp <name>`)
//!   `/wps`             lists them in chat with map coordinates
//!   `/ping [label]`    a ping where you stand, gone after 30 s
//! and from the DLL: middle mouse pings where you look (`arkmods mark ping x y z`).
//!
//! The server keeps the list (`<map>/marks.tsv`, waypoints only) and sends each DLL player
//! `arkmods mark <id>|<w|p>|x|y|z|lat|lon|by|name` and `arkmods unmark <id>` through the
//! live-mods channel (players.rs); a player who joins gets `marks-clear` and the whole list.
//! Chat commands are taken in front of `ServerSendChatMessage` (rpc.rs), so they never
//! reach the chat box.

pub const PING_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Waypoint,
    Ping,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub id: u32,
    pub kind: Kind,
    pub pos: [f32; 3],
    pub by: String,
    pub name: String,
    pub born_ms: u64,
}

#[derive(Debug, PartialEq)]
pub enum Cmd {
    Waypoint(String),
    Delete(String),
    Ping(String),
    List,
}

/// Text that goes inside a quoted console argument and between `|` fields.
pub fn clean(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '"' | '|' | '\\' | '\t' | '\n' | '\r')).collect::<String>().trim().chars().take(40).collect()
}

pub fn parse_chat(text: &str) -> Option<Cmd> {
    let t = text.trim();
    let (word, rest) = t.split_once(char::is_whitespace).unwrap_or((t, ""));
    let rest = clean(rest);
    match word.to_ascii_lowercase().as_str() {
        "/wp" | "/waypoint" => {
            let (w2, r2) = rest.split_once(char::is_whitespace).unwrap_or((&rest, ""));
            match w2.to_ascii_lowercase().as_str() {
                "del" | "delete" | "rm" | "remove" if !r2.trim().is_empty() => Some(Cmd::Delete(clean(r2))),
                _ => Some(Cmd::Waypoint(rest)),
            }
        }
        "/unwp" if !rest.is_empty() => Some(Cmd::Delete(rest)),
        "/wps" | "/waypoints" => Some(Cmd::List),
        "/ping" => Some(Cmd::Ping(rest)),
        _ => None,
    }
}

/// A DLL's `arkmods mark ping <x> <y> <z> [label]` (or `wp ... <name>`).
pub fn parse_client(text: &str) -> Option<(Kind, [f32; 3], String)> {
    let rest = text.trim().strip_prefix("arkmods mark ")?;
    let mut it = rest.splitn(5, ' ');
    let kind = match it.next()? {
        "ping" => Kind::Ping,
        "wp" => Kind::Waypoint,
        _ => return None,
    };
    let mut pos = [0f32; 3];
    for v in &mut pos {
        *v = it.next()?.parse().ok().filter(|f: &f32| f.is_finite())?;
    }
    Some((kind, pos, clean(it.next().unwrap_or(""))))
}

/// Map coordinates (latitude, longitude) from a world position, the way the game's own
/// map does it: `(Y - LatitudeOrigin) / LatitudeScale`, `(X - LongitudeOrigin) / LongitudeScale`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geo {
    pub lat_origin: f32,
    pub lat_scale: f32,
    pub lon_origin: f32,
    pub lon_scale: f32,
}

impl Geo {
    /// A map that doesn't set its own (The Island): `UVictoryCore::CalculateGPSCoordinates`
    /// falls back to origin -400000 and 800 units per GPS step (0..999), i.e. 8000 per
    /// degree of the 0..100 map coordinates (constants read from ShooterGame.exe).
    pub const DEFAULT: Geo = Geo { lat_origin: -400_000.0, lat_scale: 8000.0, lon_origin: -400_000.0, lon_scale: 8000.0 };

    pub fn lat_lon(&self, p: [f32; 3]) -> Option<(f32, f32)> {
        (self.lat_scale != 0.0 && self.lon_scale != 0.0).then(|| ((p[1] - self.lat_origin) / self.lat_scale, (p[0] - self.lon_origin) / self.lon_scale))
    }
}

pub fn encode(m: &Mark, geo: Option<Geo>) -> String {
    let (lat, lon) = geo.and_then(|g| g.lat_lon(m.pos)).map_or(("-".into(), "-".into()), |(a, o)| (format!("{a:.1}"), format!("{o:.1}")));
    let k = if m.kind == Kind::Waypoint { 'w' } else { 'p' };
    format!("mark {}|{k}|{:.0}|{:.0}|{:.0}|{lat}|{lon}|{}|{}", m.id, m.pos[0], m.pos[1], m.pos[2], m.by, m.name)
}

#[derive(Default)]
pub struct Board {
    pub marks: Vec<Mark>,
    next: u32,
}

impl Board {
    /// Adds a mark; returns its id and the ids it replaced (a waypoint of the same name,
    /// or the same player's previous ping).
    pub fn add(&mut self, kind: Kind, pos: [f32; 3], by: &str, name: &str, now_ms: u64) -> (u32, Vec<u32>) {
        let name = if name.is_empty() && kind == Kind::Waypoint {
            let n = self.marks.iter().filter(|m| m.kind == Kind::Waypoint).count() + 1;
            format!("{by} {n}")
        } else {
            name.to_string()
        };
        let replaced: Vec<u32> = self
            .marks
            .iter()
            .filter(|m| m.kind == kind && if kind == Kind::Waypoint { m.name.eq_ignore_ascii_case(&name) } else { m.by == by })
            .map(|m| m.id)
            .collect();
        self.marks.retain(|m| !replaced.contains(&m.id));
        self.next += 1;
        let id = self.next;
        self.marks.push(Mark { id, kind, pos, by: by.to_string(), name, born_ms: now_ms });
        (id, replaced)
    }

    pub fn remove_named(&mut self, name: &str) -> Option<u32> {
        let i = self.marks.iter().position(|m| m.kind == Kind::Waypoint && m.name.eq_ignore_ascii_case(name))?;
        Some(self.marks.remove(i).id)
    }

    pub fn expire(&mut self, now_ms: u64) -> Vec<u32> {
        let gone: Vec<u32> = self.marks.iter().filter(|m| m.kind == Kind::Ping && now_ms.saturating_sub(m.born_ms) >= PING_MS).map(|m| m.id).collect();
        self.marks.retain(|m| !gone.contains(&m.id));
        gone
    }

    pub fn get(&self, id: u32) -> Option<&Mark> {
        self.marks.iter().find(|m| m.id == id)
    }

    /// Waypoints as `x y z by name` lines, tab separated.
    pub fn to_tsv(&self) -> String {
        self.marks
            .iter()
            .filter(|m| m.kind == Kind::Waypoint)
            .map(|m| format!("{}\t{}\t{}\t{}\t{}\n", m.pos[0], m.pos[1], m.pos[2], m.by, m.name))
            .collect()
    }

    pub fn from_tsv(text: &str) -> Board {
        let mut b = Board::default();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let [x, y, z, by, name] = f[..] else { continue };
            let (Ok(x), Ok(y), Ok(z)) = (x.parse(), y.parse(), z.parse()) else { continue };
            b.add(Kind::Waypoint, [x, y, z], by, name, 0);
        }
        b
    }
}

#[cfg(target_os = "linux")]
pub use live::{client_command, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::players::{self, Player};
    use crate::rpc::{self, Wrapped};
    use crate::reflect;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static CHAT_ORIG: AtomicUsize = AtomicUsize::new(0);
    static CHAT_FN: AtomicUsize = AtomicUsize::new(0);
    /// Chat commands caught by the wrapper: (player controller, command). Both run on the
    /// game thread; the tick handles them where it knows who is on.
    static CAUGHT: Mutex<Vec<(usize, Cmd)>> = Mutex::new(Vec::new());
    static CAUGHT_COUNT: AtomicUsize = AtomicUsize::new(0);

    struct Live {
        dir: PathBuf,
        board: Board,
        /// DLL players who have the whole list.
        synced: HashSet<Player>,
        geo: Option<Geo>,
        tries: u32,
        hooked: bool,
    }

    static LIVE: Mutex<Option<Live>> = Mutex::new(None);

    fn now_ms() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
    }

    extern "C" fn w_chat(this: usize, stack: usize, result: usize) {
        if let Some(locals) = rpc::locals(stack, CHAT_FN.load(Ordering::Relaxed)) {
            let text = players::fstring(locals as *const u8);
            if let Some(cmd) = parse_chat(&text) {
                CAUGHT_COUNT.fetch_add(1, Ordering::Relaxed);
                if let Ok(mut c) = CAUGHT.lock() {
                    c.push((this, cmd));
                }
                return;
            }
        }
        rpc::call_orig(&CHAT_ORIG, this, stack, result)
    }

    /// Where a player is: their pawn's root, or what it rides (attached roots hold
    /// positions relative to their parent).
    fn location(pc: usize) -> Option<[f32; 3]> {
        let pawn = reflect::get::<usize>(pc, "Pawn").filter(|&p| p != 0)?;
        let mut c = reflect::get::<usize>(pawn, "RootComponent").filter(|&r| r != 0)?;
        for _ in 0..8 {
            match reflect::get::<usize>(c, "AttachParent") {
                Some(p) if p != 0 => c = p,
                _ => break,
            }
        }
        reflect::get::<[f32; 3]>(c, "RelativeLocation")
    }

    /// The world's settings are the persistent level's first actor, as the Linux
    /// `UWorld::GetWorldSettings` (0x297e740) reads them: `world+0xF8` is the level,
    /// `level+0x88` its actor list (neither is reflected).
    fn geo() -> Option<Geo> {
        let world = reflect::game_world();
        if world == 0 {
            return None;
        }
        let level = unsafe { *((world + 0xf8) as *const usize) };
        if level == 0 || unsafe { *((level + 0x90) as *const i32) } < 1 {
            return None;
        }
        let ws = unsafe { **((level + 0x88) as *const *const usize) };
        if !reflect::is_a(ws, "PrimalWorldSettings") {
            return None;
        }
        let g = Geo {
            lat_origin: reflect::get(ws, "LatitudeOrigin")?,
            lat_scale: reflect::get(ws, "LatitudeScale")?,
            lon_origin: reflect::get(ws, "LongitudeOrigin")?,
            lon_scale: reflect::get(ws, "LongitudeScale")?,
        };
        let overridden = reflect::get::<u8>(ws, "bOverrideLongitudeAndLatitude").unwrap_or(0) != 0;
        Some(if overridden && g.lat_scale != 0.0 && g.lon_scale != 0.0 { g } else { Geo::DEFAULT })
    }

    fn say(pc: usize, text: &str) {
        let t = text.replace('"', "'");
        players::call_on(pc, &format!("ClientServerChatDirectMessage \"{t}\" (R=0.45,G=0.85,B=1.0,A=1.0) 0"));
    }

    fn save(l: &Live) {
        let tmp = l.dir.join("marks.tsv.tmp");
        if std::fs::write(&tmp, l.board.to_tsv()).is_ok() {
            let _ = std::fs::rename(&tmp, l.dir.join("marks.tsv"));
        }
    }

    fn broadcast(l: &Live, capable: &HashSet<Player>, msgs: &[String]) {
        for p in capable.iter().filter(|p| l.synced.contains(p)) {
            for m in msgs {
                players::send(*p, m);
            }
        }
    }

    fn added(l: &mut Live, capable: &HashSet<Player>, id: u32, replaced: Vec<u32>) {
        let mut msgs: Vec<String> = replaced.iter().map(|r| format!("unmark {r}")).collect();
        if let Some(m) = l.board.get(id) {
            msgs.push(encode(m, l.geo));
            eprintln!("livemods: marks: {}", encode(m, l.geo));
        }
        broadcast(l, capable, &msgs);
    }

    fn coords(l: &Live, p: [f32; 3]) -> String {
        l.geo.and_then(|g| g.lat_lon(p)).map_or(format!("{:.0} {:.0}", p[0], p[1]), |(a, o)| format!("{a:.1}, {o:.1}"))
    }

    fn run(l: &mut Live, on: &[Player], capable: &HashSet<Player>, pc: usize, cmd: Cmd) {
        let who = on.iter().find(|p| p.pc == pc).map(|p| clean(&players::name(*p))).unwrap_or_else(|| "server".into());
        let now = now_ms();
        match cmd {
            Cmd::Waypoint(name) | Cmd::Ping(name) if location(pc).is_none() => {
                let _ = name;
                say(pc, "Can't tell where you are right now.");
            }
            Cmd::Waypoint(name) => {
                let pos = location(pc).unwrap();
                let (id, replaced) = l.board.add(Kind::Waypoint, pos, &who, &name, now);
                let moved = !replaced.is_empty();
                added(l, capable, id, replaced);
                save(l);
                let m = l.board.get(id).unwrap();
                say(pc, &format!("Waypoint '{}' {} at {}.", m.name, if moved { "moved" } else { "set" }, coords(l, pos)));
            }
            Cmd::Ping(label) => {
                let pos = location(pc).unwrap();
                let (id, replaced) = l.board.add(Kind::Ping, pos, &who, &label, now);
                added(l, capable, id, replaced);
            }
            Cmd::Delete(name) => match l.board.remove_named(&name) {
                Some(id) => {
                    broadcast(l, capable, &[format!("unmark {id}")]);
                    save(l);
                    say(pc, &format!("Waypoint '{name}' removed."));
                }
                None => say(pc, &format!("No waypoint called '{name}'.")),
            },
            Cmd::List => {
                let wps: Vec<String> = l.board.marks.iter().filter(|m| m.kind == Kind::Waypoint).map(|m| format!("{} ({})", m.name, coords(l, m.pos))).collect();
                say(pc, &if wps.is_empty() { "No waypoints yet: type /wp <name> to set one where you stand.".into() } else { format!("Waypoints: {}", wps.join("; ")) });
            }
        }
    }

    /// A DLL player's own mark (`arkmods mark ...`).
    pub fn client_command(p: Player, text: &str, capable: &HashSet<Player>) {
        let Some((kind, pos, name)) = parse_client(text) else { return };
        let Ok(mut g) = LIVE.lock() else { return };
        let Some(l) = g.as_mut() else { return };
        let who = clean(&players::name(p));
        let (id, replaced) = l.board.add(kind, pos, &who, &name, now_ms());
        added(l, capable, id, replaced);
        if kind == Kind::Waypoint {
            save(l);
        }
    }

    fn install(l: &mut Live) {
        if l.hooked || l.tries >= 8 * 1024 {
            return;
        }
        l.tries += 1;
        if l.tries % 1024 != 1 {
            return;
        }
        match rpc::wrap("ShooterPlayerController", "ServerSendChatMessage", "MARKS_ServerSendChatMessage", w_chat, &CHAT_ORIG) {
            Wrapped::NoClass => {}
            Wrapped::Failed(why) => {
                eprintln!("livemods: marks: {why}; chat commands off");
                l.hooked = true;
            }
            Wrapped::Ok(f) => {
                CHAT_FN.store(f, Ordering::Relaxed);
                eprintln!("livemods: marks: chat commands on (/wp, /wps, /ping)");
                l.hooked = true;
            }
        }
    }

    /// Game thread, every tick.
    pub fn tick(dir: &Path, on: &[Player], capable: &HashSet<Player>) {
        let Ok(mut g) = LIVE.lock() else { return };
        let l = g.get_or_insert_with(|| Live {
            dir: dir.to_path_buf(),
            board: Board::from_tsv(&std::fs::read_to_string(dir.join("marks.tsv")).unwrap_or_default()),
            synced: HashSet::new(),
            geo: None,
            tries: 0,
            hooked: false,
        });
        install(l);
        if l.geo.is_none() {
            l.geo = geo();
        }
        let caught = std::mem::take(&mut *CAUGHT.lock().unwrap());
        for (pc, cmd) in caught {
            run(l, on, capable, pc, cmd);
        }
        let gone = l.board.expire(now_ms());
        if !gone.is_empty() {
            let msgs: Vec<String> = gone.iter().map(|id| format!("unmark {id}")).collect();
            broadcast(l, capable, &msgs);
        }
        l.synced.retain(|p| capable.contains(p));
        for &p in capable {
            if l.synced.insert(p) {
                players::send(p, "marks-clear");
                for m in &l.board.marks {
                    players::send(p, &encode(m, l.geo));
                }
                players::send(p, "marks-end");
            }
        }
        self_test(l);
    }

    /// `<map>/marks.selftest`: proves on a testmap with nobody on that the chat hook is in
    /// the engine's path (a `/wp` sent through the engine's own call on the controller
    /// class default is caught before chat), that map coordinates come from the world's
    /// settings, and that waypoints survive a reload from disk. Result in `marks.selftest.res`.
    fn self_test(l: &mut Live) {
        let req = l.dir.join("marks.selftest");
        if !req.exists() {
            return;
        }
        let _ = std::fs::remove_file(&req);
        let mut out = vec![format!("chat hook: {:#x} (fn {:#x})", CHAT_ORIG.load(Ordering::Relaxed), CHAT_FN.load(Ordering::Relaxed))];
        out.push(format!("geo: {:?}; (0,0) -> {:?}", l.geo, l.geo.and_then(|g| g.lat_lon([0.0, 0.0, 0.0]))));
        let before = CAUGHT_COUNT.load(Ordering::Relaxed);
        let base = rpc::root_uobject_class();
        let find: extern "C" fn(usize, usize, *const u32, bool) -> usize = unsafe { std::mem::transmute(rpc::STATIC_FIND_OBJECT) };
        let path: Vec<u32> = "/Script/ShooterGame.Default__ShooterPlayerController".chars().map(|c| c as u32).chain([0]).collect();
        let cdo = if base != 0 { find(base, 0, path.as_ptr(), false) } else { 0 };
        let called = cdo != 0 && players::call_on(cdo, "ServerSendChatMessage \"/wp selftest-chat\" 0");
        let caught = std::mem::take(&mut *CAUGHT.lock().unwrap());
        out.push(format!(
            "chat through engine: cdo={cdo:#x} called={called} caught={} cmd={:?}",
            CAUGHT_COUNT.load(Ordering::Relaxed) - before,
            caught.iter().find(|(pc, _)| *pc == cdo).map(|(_, c)| c)
        ));
        let (id, _) = l.board.add(Kind::Waypoint, [1000.0, 2000.0, 3000.0], "selftest", "selftest", now_ms());
        save(l);
        let back = Board::from_tsv(&std::fs::read_to_string(l.dir.join("marks.tsv")).unwrap_or_default());
        let found = back.marks.iter().find(|m| m.name == "selftest").map(|m| (m.pos, m.by.clone()));
        out.push(format!("saved+reloaded: {found:?}; message: {}", encode(l.board.get(id).unwrap(), l.geo)));
        l.board.remove_named("selftest");
        save(l);
        out.push(format!("waypoints now: {}", l.board.marks.iter().filter(|m| m.kind == Kind::Waypoint).count()));
        let _ = std::fs::write(l.dir.join("marks.selftest.res"), out.join("\n") + "\n");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_commands() {
        assert_eq!(parse_chat("/wp Base"), Some(Cmd::Waypoint("Base".into())));
        assert_eq!(parse_chat("/WP  Big \"Rex\" cave "), Some(Cmd::Waypoint("Big Rex cave".into())));
        assert_eq!(parse_chat("/wp del Base"), Some(Cmd::Delete("Base".into())));
        assert_eq!(parse_chat("/wp del"), Some(Cmd::Waypoint("del".into())));
        assert_eq!(parse_chat("/unwp Base"), Some(Cmd::Delete("Base".into())));
        assert_eq!(parse_chat("/wps"), Some(Cmd::List));
        assert_eq!(parse_chat("/ping"), Some(Cmd::Ping(String::new())));
        assert_eq!(parse_chat("hello /wp"), None);
        assert_eq!(parse_chat("/wpx"), None);
    }

    #[test]
    fn client_marks() {
        assert_eq!(parse_client("arkmods mark ping 1.5 -2 300 look here"), Some((Kind::Ping, [1.5, -2.0, 300.0], "look here".into())));
        assert_eq!(parse_client("arkmods mark ping 1 2"), None);
        assert_eq!(parse_client("arkmods mark ping 1 2 NaN"), None);
        assert_eq!(parse_client("arkmods mounted 5"), None);
    }

    #[test]
    fn same_name_moves_and_pings_replace_and_expire() {
        let mut b = Board::default();
        let (a, r) = b.add(Kind::Waypoint, [0.0; 3], "Jon", "Base", 0);
        assert!(r.is_empty());
        let (a2, r) = b.add(Kind::Waypoint, [5.0; 3], "Sam", "base", 0);
        assert_eq!(r, vec![a]);
        assert_eq!(b.get(a2).unwrap().pos, [5.0; 3]);
        let (p1, _) = b.add(Kind::Ping, [1.0; 3], "Jon", "", 1000);
        let (_, r) = b.add(Kind::Ping, [2.0; 3], "Jon", "", 2000);
        assert_eq!(r, vec![p1]);
        b.add(Kind::Ping, [3.0; 3], "Sam", "", 2000);
        assert!(b.expire(2000 + PING_MS - 1).is_empty());
        assert_eq!(b.expire(2000 + PING_MS).len(), 2);
        assert_eq!(b.marks.len(), 1);
        let (_, _) = b.add(Kind::Waypoint, [0.0; 3], "Jon", "", 0);
        assert!(b.marks.iter().any(|m| m.name == "Jon 2"));
    }

    #[test]
    fn waypoints_survive_a_reload_and_pings_do_not() {
        let mut b = Board::default();
        b.add(Kind::Waypoint, [1.0, -2.5, 3.0], "Jon", "Metal cave", 0);
        b.add(Kind::Ping, [9.0; 3], "Jon", "", 0);
        let back = Board::from_tsv(&b.to_tsv());
        assert_eq!(back.marks.len(), 1);
        assert_eq!((back.marks[0].pos, back.marks[0].name.as_str(), back.marks[0].by.as_str()), ([1.0, -2.5, 3.0], "Metal cave", "Jon"));
    }

    #[test]
    fn message_carries_map_coordinates() {
        let island = Geo { lat_origin: -400_000.0, lat_scale: 8000.0, lon_origin: -400_000.0, lon_scale: 8000.0 };
        let m = Mark { id: 7, kind: Kind::Waypoint, pos: [80_000.0, -40_000.0, 100.0], by: "Jon".into(), name: "Base".into(), born_ms: 0 };
        assert_eq!(encode(&m, Some(island)), "mark 7|w|80000|-40000|100|45.0|60.0|Jon|Base");
        assert_eq!(encode(&m, None), "mark 7|w|80000|-40000|100|-|-|Jon|Base");
    }
}
