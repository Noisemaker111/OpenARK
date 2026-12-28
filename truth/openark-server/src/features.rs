//! What counts as a feature, and when it matches. Stock decides both: a fact about the world is only held against a build
//! when the real server showed it in most recordings of the same save and never showed anything else.
use ark_server_net::wire_proxy::gameplay::referred;
use ark_server_net::wire_proxy::{WireDir, WireEvent, WireValue};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

pub struct Session {
    pub name: String,
    /// The saved world it started from.
    pub world: String,
    pub stock: Vec<WireEvent>,
    pub ours: Vec<WireEvent>,
    /// Why some recorded requests could not be sent, if any.
    pub unsent: Option<String>,
    pub note: String,
    /// The recording, read: it is the same whatever stands in for the server.
    read: OnceLock<Arc<View>>,
}

impl Session {
    pub fn new(name: String, world: String, stock: Vec<WireEvent>, ours: Vec<WireEvent>) -> Self {
        Self { name, world, stock, ours, unsent: None, note: String::new(), read: OnceLock::new() }
    }
}

/// Both sides of every session, read.
fn read(sessions: &[&Session]) -> Vec<Pair> {
    std::thread::scope(|t| {
        let runs: Vec<_> = sessions.iter().map(|s| t.spawn(|| (s.read.get_or_init(|| Arc::new(view(&s.stock))).clone(), Arc::new(view(&s.ours))))).collect();
        runs.into_iter().map(|r| r.join().expect("a session could not be read")).collect()
    })
}

pub struct Feature {
    pub name: String,
    /// None: it matches.
    pub why: Option<String>,
}

/// Requests and replies of the movement stream; they are judged together, as walking.
const MOVES: [&str; 13] = [
    "ServerMove", "ServerMoveDual", "ServerMoveOld", "ServerMoveOnlyRotation", "ServerSetRunning", "ServerUpdateLevelVisibility",
    "ServerRequestActorItems", "ServerStayAlive", "ClientAckGoodMove", "ClientAdjustPosition", "ClientStayAlive",
    "RPCStayAlive", "ClientVeryShortAdjustPosition",
];
/// How the server puts a player where it has them. It says the short one when they stand still.
/// @derived ShooterGameServer.pdb UCharacterMovementComponent::SendClientAdjustment (0x24dae00)
pub const PUTS_RIGHT: [&str; 2] = ["ClientAdjustPosition", "ClientVeryShortAdjustPosition"];
/// What every client asks as it joins; the answers are judged together, as joining.
const JOINING: [&str; 12] = [
    "ServerReceivedPlayerControllerAck", "ServerSetSupressAdminIcon", "ServerShortTimeout", "ServerReadMessageOFTheDay", "ServerGlobalCommand",
    "ServerAcknowledgePossession", "ServerAddAchievementID", "ServerSetSubscribedApp", "ServerRequestDinoOrderGroups", "ServerCheckClientPossession",
    // Structures Plus asks for what can be pulled by itself as soon as the player is in, and says each thing's name back.
    "UpdatePullListFromServerEvent", "SendTranslatedPullListToServer",
];
/// How long after a request its replies still count as replies.
const REPLY_MS: u64 = 1500;
/// What a player finds in view arrives within this of the first creature; what comes later walked in, or the player did.
pub const ARRIVING_MS: u64 = 12_000;
/// Requests this close together share their replies.
const BURST_MS: u64 = 150;
/// How much sooner than usual a reply can come.
const EARLY_MS: u64 = 50;

/// The scene a recording is a take of (`tribe-take2` is one of `tribe`). The first six recordings are takes of one: a survivor
/// going about their day in the same place. A fact is held against what the takes of its own scene agree on.
/// What follows a restart is a scene of its own (`save-take1-after` is one of `save-after`).
fn scene(session: &str) -> String {
    session.split_once("-take").map_or(String::new(), |(scene, take)| format!("{scene}{}", if take.ends_with("-after") { "-after" } else { "" }))
}

/// What the player did is named by its scene, or by its recording when that is the only take.
pub fn label(session: &str) -> String {
    if session.contains("-take") { scene(session) } else { session.into() }
}

/// Enough recordings to call it a fact and not a coincidence.
fn most(stock_has: usize, sessions: usize) -> bool {
    stock_has >= 2 && stock_has * 3 >= sessions * 2
}

type Args = Vec<(String, WireValue)>;
/// What a connection's numbers stand for: things the server showed, and files and map objects it named by path.
#[derive(Default)]
struct Names {
    shown: HashMap<u32, (String, String)>,
    paths: HashMap<u32, String>,
    /// What each number is first shown to be. A weapon can come just before the hands that hold it, and the game fills that in.
    first: HashMap<u32, (String, String)>,
}
/// Where a thing is. A creature that walks says a new one at every step.
const MOVES_TO: &str = "ReplicatedMovement";
/// A creature seen for less than this does not show how often it moves, ms.
const SHOWS_ITS_PACE_MS: u64 = 10_000;

/// A creature nothing identifies, and a thing whose place was not said: counted, because they cannot be told apart.
const UNNAMED: &str = "unnamed";

/// One side of a session with connection-local numbers replaced by names that survive a reconnect.
#[derive(Default)]
struct View {
    /// Class -> persistent identity -> times it was spawned.
    seen: BTreeMap<String, BTreeMap<String, u32>>,
    /// When each creature first came into view: which -> ms after the first of them.
    came: BTreeMap<(String, String), u64>,
    /// How long the world was in view, ms.
    lasted: u64,
    /// (class, property) -> identity -> every value it took, in order.
    state: BTreeMap<(String, String), BTreeMap<String, Vec<WireValue>>>,
    /// The last value said of each. `state` leaves out one as good as the one before it, so its last can be older.
    ended: BTreeMap<(String, String), BTreeMap<String, WireValue>>,
    /// When each thing first and last said where it is, ms.
    moved: BTreeMap<(String, String), (u64, u64)>,
    /// Packets no reader of ARK's protocol can make sense of, and words about things never shown: whose -> how many.
    unreadable: BTreeMap<String, usize>,
    /// The server's word on where the player was at each move: (the move's own time, their place if it moved them back).
    path: Vec<(f64, Option<[f64; 3]>)>,
    /// Calls on what the player owns, in order: (ms, class, name, args).
    calls: Vec<(u64, String, String, Args)>,
    requests: Vec<(u64, String)>,
}

fn location(e: &WireEvent) -> Option<[f64; 3]> {
    let loc = e.detail.as_deref()?.strip_prefix("loc=[")?.split_once(']')?.0;
    let n: Vec<f64> = loc.split(',').filter_map(|v| v.parse().ok()).collect();
    n.try_into().ok()
}

/// `Slots[3]` and `Slots[4]` are one property.
fn property(p: &str) -> &str {
    p.split('[').next().unwrap_or(p)
}

fn is_controller(class: &str) -> bool {
    class.contains("PlayerController")
}

/// The persistent identity of every spawn, by its place in the stream (numbers are reused).
fn identities(events: &[WireEvent]) -> Vec<Option<(String, String)>> {
    let mut open: HashMap<u32, usize> = HashMap::new();
    let mut pawn = None;
    let mut dino: HashMap<usize, String> = HashMap::new();
    // Who holds each weapon: it appears wherever they are standing at that moment.
    let mut holder: HashMap<usize, u32> = HashMap::new();
    let mut me_guid = None;
    for (i, e) in events.iter().enumerate().filter(|(_, e)| e.dir == WireDir::S2C) {
        let Some(g) = e.guid else { continue };
        if e.kind == "spawn" {
            open.insert(g, i);
            // The server can say who the player is before it shows them.
            if pawn.is_none() && me_guid == Some(g) {
                pawn = Some(i);
            }
        }
        if let Some(&at) = open.get(&g) {
            let id: Vec<String> = ["DinoID1", "DinoID2"]
                .iter()
                .filter_map(|k| e.props.iter().find(|(n, _)| n == k))
                .map(|(_, v)| v.display_short())
                .collect();
            if let Some((_, WireValue::Guid(by))) = e.props.iter().find(|(n, _)| n == "Instigator") {
                holder.entry(at).or_insert(*by);
            }
            if !id.is_empty() {
                dino.entry(at).or_insert_with(|| id.join(":"));
            }
        }
        if e.kind == "rpc"
            && e.name.as_deref() == Some("ClientRestart")
            && let Some((_, WireValue::Guid(p))) = e.args.iter().find(|(n, _)| n == "NewPawn")
        {
            pawn = open.get(p).copied().or(pawn);
            me_guid = Some(*p);
        }
    }
    let me = pawn.and_then(|i| location(&events[i]));
    events
        .iter()
        .enumerate()
        .map(|(i, e)| {
            if e.dir != WireDir::S2C || e.kind != "spawn" {
                return None;
            }
            let class = e.class.clone().or_else(|| e.actor.clone()).unwrap_or_else(|| "unknown class".into());
            let single = is_controller(&class) || ["GameState", "DayCycle", "WorldSettings", "PlayerState"].iter().any(|s| class.contains(s));
            let creature = class.contains("Character_BP");
            let near = |l: [f64; 3]| me.is_some_and(|m| (m[0] - l[0]).hypot(m[1] - l[1]) < 100.0);
            let id = if pawn == Some(i) {
                "me".to_string()
            } else if single {
                "the".to_string()
            } else if let Some(d) = dino.get(&i) {
                d.clone()
            } else if creature {
                UNNAMED.into()
            } else if class.starts_with("Weap") && holder.get(&i).is_some() && holder.get(&i).copied() == me_guid {
                "mine".into()
            } else if let Some(l) = location(e) {
                if class.starts_with("Weap") && near(l) { "mine".into() } else { format!("{:.0},{:.0},{:.0}", l[0], l[1], l[2]) }
            } else {
                UNNAMED.into()
            };
            Some((class, id))
        })
        .collect()
}

fn view(events: &[WireEvent]) -> View {
    let ids = identities(events);
    let mut v = View::default();
    let mut now = Names::default();
    let mut owned: BTreeSet<u32> = BTreeSet::new();
    let mut began = None;
    for (e, id) in events.iter().zip(&ids) {
        if let (Some(g), Some(id)) = (e.guid, id) { now.first.entry(g).or_insert_with(|| id.clone()); }
    }
    for (i, e) in events.iter().enumerate() {
        if e.dir == WireDir::C2S {
            if e.kind == "rpc"
                && let Some(n) = &e.name
            {
                v.requests.push((e.t_ms, n.clone()));
            }
            // The client can be the first to use the player's inventory, and then the server never says its name.
            if e.kind == "subobject"
                && let (Some(g), Some(p), Some(n)) = (e.guid.filter(|g| *g > 1), e.actor_guid, &e.name)
                && !now.shown.contains_key(&g)
                && let Some((class, id)) = now.shown.get(&p).cloned()
            {
                now.shown.insert(g, (format!("{class}/{n}"), id));
                if owned.contains(&p) { owned.insert(g); }
            }
            continue;
        }
        if e.kind == "raw_undecoded" {
            let whose = e.class.as_deref().or(e.actor.as_deref()).or(e.ch_type.as_deref()).unwrap_or("a packet");
            *v.unreadable.entry(whose.into()).or_default() += 1;
            continue;
        }
        let Some(g) = e.guid else { continue };
        match e.kind.as_str() {
            "path" => {
                now.paths.insert(g, e.name.clone().unwrap_or_default());
            }
            "spawn" => {
                now.shown.remove(&g);
                owned.remove(&g);
                if let Some((class, id)) = ids[i].clone() {
                    // Tribe notices come on the player's own state.
                    if is_controller(&class) || id == "me" || (class.starts_with("Weap") && id == "mine") || (class.contains("PlayerState") && id == "the") {
                        owned.insert(g);
                    }
                    let times = v.seen.entry(class.clone()).or_default().entry(id.clone()).or_default();
                    *times += 1;
                    if is_creature(&class) {
                        let after = e.t_ms.saturating_sub(*began.get_or_insert(e.t_ms));
                        if *times == 1 {
                            v.came.insert((class.clone(), id.clone()), after);
                        }
                    }
                    now.shown.insert(g, (class, id));
                }
            }
            "subobject" if e.name.as_deref() != Some("deleted") => {
                if let (Some(p), Some(n)) = (e.actor_guid, &e.name)
                    && let Some((class, id)) = now.shown.get(&p).cloned()
                {
                    if owned.contains(&p) {
                        owned.insert(g);
                    }
                    // The map's own trees have no name but their path, and many share the last word of it.
                    let path = e.detail.as_deref().and_then(|d| d.split(';').find_map(|p| p.strip_prefix("object_path=")));
                    let id = path.filter(|_| id == UNNAMED && !is_creature(&class)).map_or(id, str::to_ascii_lowercase);
                    now.shown.insert(g, (format!("{class}/{n}"), id));
                }
            }
            "props" => {
                if let Some((class, id)) = now.shown.get(&g).cloned() {
                    for (p, val) in &e.props {
                        if stalled(p, val) { continue }
                        let val = named(val, &now);
                        v.ended.entry((class.clone(), p.clone())).or_default().insert(id.clone(), val.clone());
                        let all = v.state.entry((class.clone(), p.clone())).or_default().entry(id.clone()).or_default();
                        if all.last().is_none_or(|last| !same(last, &val)) {
                            if p == MOVES_TO { v.moved.entry((class.clone(), id.clone())).or_insert((e.t_ms, e.t_ms)).1 = e.t_ms; }
                            all.push(val);
                        }
                    }
                } else {
                    *v.unreadable.entry("something never shown".into()).or_default() += 1;
                }
            }
            "rpc" => {
                // The server can name a component in the call that first uses it, and never describe it.
                for (g, p, n) in e.detail.as_deref().map(referred).unwrap_or_default() {
                    if !now.shown.contains_key(&g) && let Some((class, id)) = now.shown.get(&p).cloned() {
                        now.shown.insert(g, (format!("{class}/{n}"), id));
                        if owned.contains(&p) { owned.insert(g); }
                    }
                }
                if let Some(n) = e.name.as_deref().filter(|n| *n == "ClientAckGoodMove" || PUTS_RIGHT.contains(n))
                    && let Some(at) = number(&e.args, "TimeStamp")
                {
                    v.path.push((at, if PUTS_RIGHT.contains(&n) { place(&e.args, "NewLoc") } else { None }));
                }
                if let (Some(n), Some((class, _))) = (&e.name, now.shown.get(&g).cloned())
                    // A wild animal's own calls answer nothing the player did.
                    && (owned.contains(&g) || (n.starts_with("Client") && !is_creature(&class)))
                    && !MOVES.contains(&n.as_str())
                {
                    let args: Args = e.args.iter().flat_map(|(k, a)| fields(k, named(a, &now))).collect();
                    let says = |key: &str, start: &str| args.iter().any(|(k, a)| k == key && matches!(a, WireValue::Str(s) if s.starts_with(start)));
                    // A supply crate first falls 30 to 90 s after the server starts and wears down from 200 s after that. The
                    // recorded server had been up for longer than its player took to load, which is as long as a replay waits.
                    let crate_wears = n == "ClientProcessNetExecCommandUnreliable" && says("forActor", "SupplyCrate_") && says("CommandName", "ReplicatedHealth");
                    if !crate_wears && (n != "ClientRunLocalConsoleCommand" || !says("Command", "arkmods ")) {
                        // `arkmods` is OpenARK's own add-on on the recorded server, not ARK.
                        v.calls.push((e.t_ms, class, n.clone(), args));
                    }
                }
            }
            _ => {}
        }
    }
    v.lasted = events.last().map_or(0, |e| e.t_ms.saturating_sub(began.unwrap_or(e.t_ms)));
    // The recorded server is across the internet and the one under test on this machine. How long each takes to say a move
    // was good is how far away it is; without that, a reply is as late as its server's own work makes it.
    let mut away: Vec<u64> = Vec::new();
    let mut moves: HashMap<u64, u64> = HashMap::new();
    for e in events.iter().filter(|e| e.kind == "rpc") {
        let Some(at) = number(&e.args, "TimeStamp").map(f64::to_bits) else { continue };
        if e.dir == WireDir::C2S {
            moves.entry(at).or_insert(e.t_ms);
        } else if let Some(asked) = moves.get(&at).filter(|_| e.name.as_deref() == Some("ClientAckGoodMove")) {
            away.push(e.t_ms.saturating_sub(*asked));
        }
    }
    away.sort();
    let away = away.get(away.len() / 2).copied().unwrap_or(0);
    for c in &mut v.calls {
        c.0 = c.0.saturating_sub(away);
    }
    v
}

fn named(v: &WireValue, now: &Names) -> WireValue {
    match v {
        WireValue::Guid(g) if *g <= 1 => WireValue::Str("none".into()),
        WireValue::Guid(g) => WireValue::Str(match (now.shown.get(g).or_else(|| now.first.get(g)), now.paths.get(g)) {
            (Some((c, i)), _) => format!("{c}#{i}"),
            // The same file is spelled in another case from one place to the next.
            (None, Some(path)) => path.to_ascii_lowercase(),
            (None, None) => "something never named".into(),
        }),
        WireValue::Array(a) => WireValue::Array(a.iter().map(|v| named(v, now)).collect()),
        // Numbers inside a longer text, such as an item's.
        WireValue::Str(s) if s.contains("NetworkGuid(") => {
            let mut parts = s.split("NetworkGuid(");
            let mut out = parts.next().unwrap_or_default().to_string();
            for part in parts {
                let (n, rest) = part.split_once(')').unwrap_or((part, ""));
                match n.parse().map(|g| named(&WireValue::Guid(g), now)) {
                    Ok(WireValue::Str(name)) => out += &format!("<{name}>{rest}"),
                    _ => out += part,
                }
            }
            WireValue::Str(out)
        }
        other => other.clone(),
    }
}

/// The frame rate of a frame that took the longest the engine counts, 0.06 s (`UEngine::UpdateTimeAndHandleMaxTickRate`, `MaxDeltaTime`):
/// all it says is that the machine stalled, as the one recorded did each time a player joined.
fn stalled(prop: &str, v: &WireValue) -> bool {
    prop == "ServerFramerate" && same(v, &WireValue::Float(1.0 / 0.06))
}

/// An argument that is a whole record, such as an item, as one argument for each thing it says.
fn fields(name: &str, v: WireValue) -> Args {
    let WireValue::Str(s) = &v else { return vec![(name.into(), v)] };
    let Some(inner) = s.strip_prefix("ItemNetInfo(ItemNetInfo { ").and_then(|s| s.strip_suffix(" })")) else { return vec![(name.into(), v)] };
    let (mut depth, mut quoted, mut from, mut parts) = (0, false, 0, Vec::new());
    let mut before = ' ';
    for (i, c) in inner.char_indices() {
        match c {
            '"' if before != '\\' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&inner[from..i]);
                from = i + 1;
            }
            _ => {}
        }
        before = c;
    }
    parts.push(&inner[from..]);
    parts.iter().filter_map(|p| p.trim().split_once(": ")).map(|(k, v)| {
        let decimal = v.contains('.').then(|| v.parse().ok()).flatten();
        (format!("{name}.{k}"), decimal.map_or_else(|| WireValue::Str(v.into()), WireValue::Float))
    }).collect()
}

/// Which item a call is about, so an item is only ever compared with the same one.
fn about<'a>(args: &'a Args) -> &'a str {
    args.iter().find(|(n, _)| n.ends_with(".item_archetype")).map_or("", |(_, v)| if let WireValue::Str(s) = v { s } else { "" })
}

fn same(a: &WireValue, b: &WireValue) -> bool {
    a.approx_eq(b, 0.01)
}

fn number(args: &Args, name: &str) -> Option<f64> {
    match args.iter().find(|(n, _)| n == name)?.1 {
        WireValue::Float(f) => Some(f),
        _ => None,
    }
}

fn place(args: &Args, name: &str) -> Option<[f64; 3]> {
    numbers(&args.iter().find(|(n, _)| n == name)?.1)?.try_into().ok()
}

/// The decimals of a value that is nothing else: one number, or a place or direction.
fn numbers(v: &WireValue) -> Option<Vec<f64>> {
    match v {
        WireValue::Float(f) => Some(vec![*f]),
        WireValue::Array(a) if !a.is_empty() => a.iter().map(|v| if let WireValue::Float(f) = v { Some(*f) } else { None }).collect(),
        _ => None,
    }
}

/// How far stock's own decimals reach from one recording to the next, and as far again on either side.
#[derive(Clone, Default)]
struct Range(Vec<(f64, f64)>);

impl Range {
    /// False when the values have different shapes, so no range covers them.
    fn take(&mut self, v: &WireValue) -> bool {
        let Some(n) = numbers(v) else { return false };
        if self.0.is_empty() {
            self.0 = n.iter().map(|x| (*x, *x)).collect();
        }
        if self.0.len() != n.len() {
            return false;
        }
        for ((lo, hi), x) in self.0.iter_mut().zip(n) {
            (*lo, *hi) = (lo.min(x), hi.max(x));
        }
        true
    }
    fn holds(&self, v: &WireValue) -> bool {
        numbers(v).is_some_and(|n| n.len() == self.0.len() && self.0.iter().zip(n).all(|((lo, hi), x)| {
            let slack = (hi - lo).max(0.01).max(1e-3 * lo.abs().max(hi.abs()));
            x >= lo - slack && x <= hi + slack
        }))
    }
    fn of<'a>(all: impl IntoIterator<Item = &'a WireValue>) -> Option<Self> {
        let mut r = Self::default();
        all.into_iter().all(|v| r.take(v)).then_some(r).filter(|r| !r.0.is_empty())
    }
    fn say(&self) -> String {
        self.0.iter().map(|(lo, hi)| format!("{lo:.2} to {hi:.2}")).collect::<Vec<_>>().join(", ")
    }
}

/// An example of each thing that is wrong, up to three where it is one thing, and how many more.
fn few(mut rows: Vec<String>) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    rows.sort();
    rows.dedup();
    let all = rows.len();
    let of = |row: &String| row.split_once(" of ").map(|(what, _)| property(what).to_string());
    let mut had = BTreeSet::new();
    let firsts: Vec<String> = rows.iter().filter(|row| of(row).is_some_and(|what| had.insert(what))).cloned().collect();
    if firsts.len() > 3 { rows = firsts } else {
        let rest: Vec<String> = rows.iter().filter(|row| !firsts.contains(row)).take(3 - firsts.len()).cloned().collect();
        rows = [firsts, rest].concat();
    }
    let more = all - rows.len();
    Some(rows.join("; ") + &if more > 0 { format!("; and {more} more") } else { String::new() })
}

/// What every feature about an answered request is called. They are all on the sheet before any scene is judged.
const ANSWERS: &str = "answers ";

#[derive(Default)]
struct Sheet(BTreeMap<String, Vec<String>>, Vec<(String, Vec<String>)>);

impl Sheet {
    /// What a creature that shows up by chance has wrong. It counts where something certain is asked too: a row of nothing but
    /// chance would be won by a server that says nothing.
    fn add_chance(&mut self, name: String, bad: Vec<String>) {
        self.1.push((name, bad));
    }
    fn settle(&mut self) {
        for (name, bad) in std::mem::take(&mut self.1) {
            if let Some(row) = self.0.get_mut(&name) { row.extend(bad) }
        }
    }
    fn add(&mut self, name: String, bad: Vec<String>) {
        self.0.entry(name).or_default().extend(bad);
    }
    /// A sheet for one scene, which can see what was answered and is added to this one when the scene is done.
    fn scene(&self) -> Sheet {
        Sheet(self.0.iter().filter(|(f, _)| f.starts_with(ANSWERS)).map(|(f, bad)| (f.clone(), bad.clone())).collect(), Vec::new())
    }
    fn join(&mut self, scene: Sheet) {
        self.1.extend(scene.1);
        for (name, bad) in scene.0.into_iter().filter(|(f, _)| !f.starts_with(ANSWERS)) { self.add(name, bad) }
    }
    /// Something a build must not do. Doing nothing at all is no way to earn it: it counts only where the build also answered a
    /// request as stock does.
    fn not(&mut self, name: String, takes: &[&Session], mut bad: Vec<String>) {
        let of: BTreeSet<String> = takes.iter().map(|s| label(&s.name)).collect();
        let theirs = |f: &str| of.iter().any(|l| f.ends_with(&format!("({l})")));
        let answers: Vec<(&String, bool)> = self.0.iter().filter(|(f, _)| f.starts_with(ANSWERS)).map(|(f, bad)| (f, bad.is_empty())).collect();
        // Some recordings only walk; then any answer in the pack will do.
        let asked = answers.iter().any(|(f, _)| theirs(f));
        if !answers.iter().any(|(f, right)| *right && (!asked || theirs(f))) {
            bad.push("it answers nothing as stock does, so what it leaves out proves nothing".into());
        }
        self.add(name, bad);
    }
}

type Pair = (Arc<View>, Arc<View>);
type Take<'a> = (&'a Session, &'a Pair);

pub fn score(sessions: &[Session]) -> Vec<Feature> {
    let sessions: Vec<&Session> = sessions.iter().collect();
    let views = read(&sessions);
    let shown: BTreeSet<String> = views.iter().flat_map(|(s, _)| s.seen.keys().cloned()).collect();
    judge(&sessions, &views, &shown)
}

const SCENES_AT_ONCE: usize = 4;

fn judge(sessions: &[&Session], views: &[Pair], known: &BTreeSet<String>) -> Vec<Feature> {
    let mut sheet = Sheet::default();
    let t = std::time::Instant::now();
    let said = |what: &str| if std::env::var_os("TRUTH_TIMES").is_some() { eprintln!("  {what} {:.1} s", t.elapsed().as_secs_f64()) };
    let extra = answered(sessions, views, &mut sheet);
    said("answered");
    // Told apart by world: the same creature starts from another place in another.
    let mut roaming: BTreeMap<&String, BTreeSet<Who>> = BTreeMap::new();
    for of in sessions.iter().map(|s| scene(&s.name)).collect::<BTreeSet<_>>() {
        let takes: Vec<Take> = sessions.iter().copied().zip(views).filter(|(s, _)| scene(&s.name) == of).collect();
        // The first recordings, which are no scene, are of different things done.
        roaming.entry(&takes[0].0.world).or_default().extend(if of.is_empty() { BTreeSet::new() } else { roamers(&takes) });
    }
    // A creature whose walk into view is chance in one world has the same legs in another. There it still has to be one that is never
    // in view from the start, wherever it starts from.
    let anywhere: BTreeSet<Who> = roaming.values().flatten().cloned().collect();
    for (world, chance) in &mut roaming {
        let stock: Vec<&View> = sessions.iter().zip(views).filter(|(s, _)| s.world == **world).map(|(_, (stock, _))| &**stock).collect();
        let late = |who: &Who| stock.iter().filter_map(|v| v.came.get(who)).all(|at| *at > ARRIVING_MS);
        chance.extend(anywhere.iter().filter(|who| late(who)).cloned());
    }
    let drawn = drawn(views);
    let uncounted = uncounted(sessions, views);
    let every: Vec<Take> = sessions.iter().copied().zip(views).collect();
    let mishaps = mishaps(&every);
    if std::env::var_os("TRUTH_MISHAPS").is_some() { eprintln!("{mishaps:#?}") }
    let one = |of: &str, mut sheet: Sheet| -> Sheet {
        let takes: Vec<Take> = sessions.iter().copied().zip(views).filter(|(s, _)| scene(&s.name) == of).collect();
        // Where a drawn thing lands is chance, so no build has to have one at the same place.
        let mut chance = roaming[&takes[0].0.world].clone();
        chance.extend(takes.iter().flat_map(|(_, (s, _))| &s.seen).filter(|(class, _)| drawn.contains(*class)).flat_map(|(class, ids)| ids.keys().map(|id| (class.clone(), id.clone()))));
        let roamers = &chance;
        let excused = strayed(&takes, roamers);
        // Each recording made after a restart starts from a world of its own, so a scene's own recordings always count.
        shown(&takes, &excused, roamers, &uncounted, &mut sheet);
        stated(&takes, &sessions.iter().copied().zip(views).filter(|(s, _)| s.world == takes[0].0.world || scene(&s.name) == of).collect::<Vec<_>>(), &excused, roamers, &every, &mishaps, &mut sheet);
        joined(&takes, &mut sheet);
        nothing_more(if of.is_empty() { "daily life" } else { of }, &takes, &every, known, &mut sheet);
        said(&format!("scene {of}"));
        sheet
    };
    let scenes: Vec<String> = sessions.iter().map(|s| scene(&s.name)).collect::<BTreeSet<_>>().into_iter().collect();
    // A few at a time: each holds a good part of its recordings again while it is judged.
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut sheets: Vec<(usize, Sheet)> = std::thread::scope(|t| {
        let some = || {
            let mut done = Vec::new();
            loop {
                let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(of) = scenes.get(k) else { return done };
                done.push((k, one(of, sheet.scene())));
            }
        };
        let runs: Vec<_> = (0..SCENES_AT_ONCE).map(|_| t.spawn(some)).collect();
        runs.into_iter().flat_map(|r| r.join().expect("a scene could not be judged")).collect()
    });
    sheets.sort_by_key(|(k, _)| *k);
    for (_, scene) in sheets { sheet.join(scene) }
    said("scenes");
    walked(sessions, views, &mut sheet);
    said("walked");
    quiet(sessions, views, extra, &mut sheet);
    sheet.settle();
    sheet.0.into_iter().map(|(name, bad)| Feature { name, why: few(bad) }).collect()
}

fn is_creature(class: &str) -> bool {
    class.contains("Character_BP")
}

fn times(v: &View, class: &str, id: &str) -> u32 {
    v.seen.get(class).and_then(|m| m.get(id)).copied().unwrap_or(0)
}

type Who = (String, String);

/// The creatures stock itself shows to be a matter of chance: in one recording of a scene they come into view, and in another of the
/// same scene, still going by then, they never do.
fn roamers(takes: &[Take]) -> BTreeSet<Who> {
    let views = || takes.iter().map(|(_, (stock, _))| stock);
    views().flat_map(|of| views().map(move |by| (of, by))).flat_map(|(of, by)| {
        of.came.iter().filter(|(who, at)| **at < by.lasted && times(by, &who.0, &who.1) == 0).map(|(who, _)| who.clone())
    }).collect()
}

/// What stock puts somewhere new each time though the few recordings here that show it happen to agree, and the most of it one
/// recording had. The hive was at six places in the 14 recordings of 2026-12-25 and 26 that show one, up to three of them in one.
const PLACED_ANEW: [(&str, u32); 1] = [("BeeHive_C", 3)];

fn placed_anew(class: &str) -> Option<u32> {
    PLACED_ANEW.iter().find(|(c, _)| *c == class).map(|(_, n)| *n)
}

/// The kinds of thing that stand somewhere else in most of stock's recordings, as supply crates do: where they land is drawn anew.
fn drawn(views: &[Pair]) -> BTreeSet<String> {
    let classes: BTreeSet<&String> = views.iter().flat_map(|(s, _)| s.seen.keys()).filter(|c| !is_creature(c)).collect();
    classes.into_iter().filter(|class| {
        let has: Vec<_> = views.iter().filter_map(|(s, _)| s.seen.get(*class)).collect();
        let alone = has.iter().enumerate().filter(|(k, ids)| ids.keys().any(|id| !has.iter().enumerate().any(|(o, other)| o != *k && other.contains_key(id)))).count();
        placed_anew(class).is_some() || most(alone, has.len())
    }).cloned().collect()
}

/// What stock shows another number of times in another take of the same scene, as the volumes that wait a random while to drop a
/// crate. That two takes of some other scene have as many is luck, so everywhere it only has to be there.
fn uncounted(sessions: &[&Session], views: &[Pair]) -> BTreeSet<Who> {
    let mut had: BTreeMap<(String, &String, &String), BTreeSet<u32>> = BTreeMap::new();
    for (s, (stock, _)) in sessions.iter().zip(views).filter(|(s, _)| !scene(&s.name).is_empty()) {
        for (class, ids) in stock.seen.iter().filter(|(class, _)| !is_creature(class)) {
            for (id, n) in ids { had.entry((scene(&s.name), class, id)).or_default().insert(*n); }
        }
    }
    had.into_iter().filter(|(_, n)| n.len() > 1).map(|((_, class, id), _)| (class.clone(), id.clone())).collect()
}

/// What can befall a creature that no player had a hand in.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Mishap { Hurt, Killed, Falls }

const MISHAPS: [Mishap; 3] = [Mishap::Hurt, Mishap::Killed, Mishap::Falls];

impl Mishap {
    fn befell(self, v: &View, who: &Who) -> bool {
        let said = |prop: &str| v.state.get(&(who.0.clone(), prop.to_string())).and_then(|m| m.get(&who.1)).map_or(&[][..], Vec::as_slice);
        let health = || said("ReplicatedCurrentHealth").iter().filter_map(|v| numbers(v)?.first().copied()).collect::<Vec<f64>>();
        match self {
            Self::Hurt => health().windows(2).any(|w| w[1] < w[0]),
            Self::Killed => { let h = health(); h.first().is_some_and(|h| *h > 0.0) && h.last().is_some_and(|h| *h <= 0.0) }
            // Its feet leave the ground, as at the edge of a rock.
            Self::Falls => said("ReplicatedMovementMode").iter().skip_while(|v| v.display_short() == "2").any(|v| v.display_short() == "2"),
        }
    }
}

/// Which creature is bitten, dies of it or drops off a rock is chance where stock shows it to be: in two scenes or more it befalls
/// some creature in one take and not in the other. Who it befalls is then not held to one scene, and how often is: a creature it
/// befalls in no more recordings than stock's own surprises of that creature (one, where stock has none: any creature can be the
/// next), in a recording with no more such surprises than stock's oddest. Recording -> creature -> what is excused.
fn mishaps(every: &[Take]) -> HashMap<String, BTreeMap<Who, BTreeSet<Mishap>>> {
    let of_scene = |name: &str| -> Vec<&Take> { every.iter().filter(|(s, _)| scene(&s.name) == scene(name)).collect() };
    let creatures = |v: &View| -> BTreeSet<Who> {
        v.state.iter().filter(|((class, prop), _)| is_creature(class) && !class.contains('/') && prop == "DinoID1")
            .flat_map(|((class, _), ids)| ids.keys().filter(|id| *id != UNNAMED).map(|id| (class.clone(), id.clone()))).collect()
    };
    let mut out: HashMap<String, BTreeMap<Who, BTreeSet<Mishap>>> = HashMap::new();
    for what in MISHAPS {
        let (mut scenes, mut of_creature, mut most_in_one) = (BTreeSet::new(), BTreeMap::<Who, usize>::new(), 0);
        let mut ours: Vec<(&String, Vec<Who>)> = Vec::new();
        for (run, (stock, build)) in every {
            let takes = of_scene(&run.name);
            let others = || takes.iter().filter(|(s, _)| s.name != run.name).map(|(_, (stock, _))| stock);
            if !scene(&run.name).is_empty() {
                let odd: Vec<Who> = creatures(stock).into_iter().filter(|who| {
                    what.befell(stock, who) && others().any(|v| times(v, &who.0, &who.1) > 0) && !others().any(|v| what.befell(v, who))
                }).collect();
                if !odd.is_empty() { scenes.insert(scene(&run.name)); }
                most_in_one = most_in_one.max(odd.len());
                for who in odd { *of_creature.entry(who).or_default() += 1; }
            }
            ours.push((&run.name, creatures(build).into_iter().filter(|who| what.befell(build, who) && !takes.iter().all(|(_, (v, _))| what.befell(v, who))).collect()));
        }
        if scenes.len() < 2 { continue }
        let mut count: BTreeMap<&Who, usize> = BTreeMap::new();
        for who in ours.iter().flat_map(|(_, who)| who) { *count.entry(who).or_default() += 1; }
        for (run, odd) in ours.iter().filter(|(_, odd)| odd.len() <= most_in_one) {
            for who in odd.iter().filter(|who| count[who] <= of_creature.get(*who).copied().unwrap_or(0).max(1)) {
                out.entry((*run).clone()).or_default().entry(who.clone()).or_default().insert(what);
            }
        }
    }
    // One that dies of a bite is excused both or neither.
    for (run, (_, build)) in every {
        if let Some(of) = out.get_mut(&run.name) {
            for (who, had) in of.iter_mut() {
                let takes = of_scene(&run.name);
                let odd = |what: Mishap| what.befell(build, who) && !takes.iter().all(|(_, (v, _))| what.befell(v, who));
                if [Mishap::Hurt, Mishap::Killed].into_iter().any(|what| odd(what) && !had.contains(&what)) {
                    had.retain(|what| *what == Mishap::Falls);
                }
            }
        }
    }
    out
}

/// For each recording, what stock shows there that a build may leave out: `roamers` it does not show.
fn strayed(takes: &[Take], roamers: &BTreeSet<Who>) -> Vec<BTreeSet<Who>> {
    takes.iter().map(|(_, (s, o))| roamers.iter().filter(|who| times(s, &who.0, &who.1) > 0 && times(o, &who.0, &who.1) == 0).cloned().collect()).collect()
}

/// Everything the world shows: the same things, as many times.
fn shown(takes: &[Take], excused: &[BTreeSet<Who>], roamers: &BTreeSet<Who>, uncounted: &BTreeSet<Who>, sheet: &mut Sheet) {
    let classes: BTreeSet<&String> = takes.iter().flat_map(|(_, (s, _))| s.seen.keys()).collect();
    for class in classes {
        let ids: BTreeSet<&String> = takes.iter().filter_map(|(_, (s, _))| s.seen.get(class)).flat_map(|m| m.keys()).collect();
        for id in ids {
            let stock: Vec<u32> = takes.iter().map(|(_, (s, _))| times(s, class, id)).filter(|c| *c > 0).collect();
            // A creature can walk out of sight and back, so only a thing that stays put is counted.
            let moves = is_creature(class) || id == UNNAMED || uncounted.contains(&(class.clone(), id.clone()));
            if !most(stock.len(), takes.len()) || (!moves && stock.iter().any(|c| *c != stock[0])) {
                continue;
            }
            let bad = takes
                .iter()
                .zip(excused)
                .filter(|(_, excused)| !excused.contains(&(class.clone(), id.clone())))
                .map(|((run, (s, o)), _)| (run, times(s, class, id), times(o, class, id)))
                .filter(|(_, s, o)| *s > 0 && if moves { *o == 0 } else { o != s })
                .map(|(run, s, o)| format!("{id} shown {o} time(s), stock {s} ({})", run.name))
                .collect();
            let name = format!("shows {class}");
            if roamers.contains(&(class.clone(), id.clone())) { sheet.add_chance(name, bad) } else { sheet.add(name, bad) }
        }
    }
}

/// Nothing in the world that stock does not have there, and nothing a player's game could not read. What wanders into view
/// differs between stock's own recordings, so a build may have as many strangers as stock's oddest recording has.
fn nothing_more(name: &str, takes: &[Take], every: &[Take], known: &BTreeSet<String>, sheet: &mut Sheet) {
    let runs: Vec<&Session> = takes.iter().map(|t| t.0).collect();
    // How many more of each class than any (other) recording of stock has, and one of them.
    let strangers = |v: &View, takes: &[Take], but: Option<usize>| -> BTreeMap<String, (u32, String)> {
        let mut more = BTreeMap::<String, (u32, String)>::new();
        for (class, ids) in &v.seen {
            for (id, had) in ids {
                let known = takes.iter().enumerate().filter(|(k, _)| Some(*k) != but).map(|(_, (_, (s, _)))| times(s, class, id)).max().unwrap_or(0);
                if *had > known {
                    more.entry(class.clone()).or_insert((0, id.clone())).0 += had - known;
                }
            }
        }
        more
    };
    let natural: Vec<_> = if takes.len() < 2 { Vec::new() } else { (0..takes.len()).map(|k| strangers(&takes[k].1.0, takes, Some(k))).collect() };
    // What lands somewhere else in most of the recordings, as supply crates do, is drawn anew each time. Its kind is too: stock's
    // long recordings all have as many crates, and never as many of each colour. So a build may have as many in all as stock has.
    let elsewhere: Vec<_> = (0..every.len()).map(|k| strangers(&every[k].1.0, every, Some(k))).collect();
    let family = |class: &str| class.split('_').next().unwrap_or(class).to_string();
    let anew: BTreeSet<&String> = every.iter().flat_map(|(_, (s, _))| s.seen.keys()).filter(|class| {
        let has = every.iter().filter(|(_, (s, _))| s.seen.contains_key(*class)).count();
        !is_creature(class) && (placed_anew(class).is_some() || most(elsewhere.iter().filter(|m| m.contains_key(*class)).count(), has))
    }).collect();
    let kinds: BTreeSet<String> = anew.iter().map(|class| family(class)).collect();
    // One kind of crate stock drew only once, or only in a recording that is not judged here, is still a crate.
    let drawn: BTreeSet<&String> = known.iter().filter(|class| {
        anew.contains(class) || (!is_creature(class) && kinds.contains(&family(class)) && every.iter().filter(|(_, (s, _))| s.seen.contains_key(*class)).count() <= 1)
    }).collect();
    let in_all = |v: &View| -> BTreeMap<String, u32> {
        let mut m = BTreeMap::new();
        for (class, ids) in v.seen.iter().filter(|(class, _)| drawn.contains(class)) {
            *m.entry(family(class)).or_default() += ids.values().sum::<u32>();
        }
        m
    };
    let mut at_most: BTreeMap<String, u32> = BTreeMap::new();
    for (of, n) in every.iter().flat_map(|(_, (s, _))| in_all(s)) {
        let m = at_most.entry(of).or_default();
        *m = (*m).max(n);
    }
    for (class, n) in PLACED_ANEW { at_most.entry(family(class)).and_modify(|m| *m = (*m).max(n)).or_insert(n); }
    // A kind no other recording of this world shows can still wander in: stock's own do, one monkey in twelve recordings. So a build
    // may have as many such kinds as stock's oddest recording of the world has.
    let world: Vec<&Take> = every.iter().filter(|(s, _)| s.world == takes[0].0.world).collect();
    let new_kinds = |v: &View, but: Option<usize>| -> Vec<String> {
        let known = |class: &String| world.iter().enumerate().any(|(k, (_, (s, _)))| Some(k) != but && s.seen.contains_key(class));
        v.seen.keys().filter(|class| is_creature(class) && !known(class)).cloned().collect()
    };
    let odd_kinds = if world.len() < 2 { 0 } else { (0..world.len()).map(|k| new_kinds(&world[k].1.0, Some(k)).len()).max().unwrap_or(0) };
    let wanderers = |m: &BTreeMap<String, (u32, String)>| m.iter().filter(|(c, _)| is_creature(c)).map(|(_, (n, _))| n).sum::<u32>();
    // Two recordings are two throws of ARK's dice, and a third often goes past both. So every pair stock has of the same place that
    // lasted no longer says how many can walk in: scenes that show mostly the same creatures are at the same place.
    let beasts_of = |takes: &[&Take]| -> BTreeSet<Who> {
        takes.iter().flat_map(|(_, (s, _))| &s.seen).filter(|(class, _)| is_creature(class)).flat_map(|(class, ids)| ids.keys().map(|id| (class.clone(), id.clone()))).collect()
    };
    let (here, longest) = (beasts_of(&takes.iter().collect::<Vec<_>>()), takes.iter().map(|(_, (s, _))| s.lasted).max().unwrap_or(0));
    let mut scenes: BTreeMap<String, Vec<&Take>> = BTreeMap::new();
    for take in every.iter().filter(|(s, _)| !scene(&s.name).is_empty()) { scenes.entry(scene(&take.0.name)).or_default().push(take); }
    let alike = scenes.values().filter(|of| {
        let there = beasts_of(of);
        of.len() > 1 && most(here.intersection(&there).count(), here.len()) && most(here.intersection(&there).count(), there.len())
    }).flat_map(|of| {
        let of: Vec<Take> = of.iter().map(|t| (*t).clone()).collect();
        (0..of.len()).filter(|k| of[*k].1.0.lasted <= longest).map(|k| wanderers(&strangers(&of[k].1.0, &of, Some(k)))).collect::<Vec<_>>()
    });
    let roam = natural.iter().map(wanderers).chain(alike).max().unwrap_or(0);
    let (mut beasts, mut things) = (Vec::new(), Vec::new());
    for (run, (_, o)) in takes {
        let more = strangers(o, takes, None);
        let n = wanderers(&more);
        if n > roam {
            beasts.push(format!("{n} stock never shows; its recordings of that place differ by {roam} ({})", run.name));
        }
        for (class, (n, id)) in &more {
            if is_creature(class) {
                continue;
            }
            // Supply crates land where they like; a wall does not.
            if drawn.contains(class) {
                continue;
            }
            let allowed = natural.iter().filter_map(|m| m.get(class)).map(|(n, _)| *n).max().unwrap_or(0);
            if *n > allowed {
                things.push(format!("{n} {class} stock never shows, such as at {id}; its recordings differ by {allowed} ({})", run.name));
            }
        }
        // Which one it is cannot be chance where stock always says it.
        for (class, ids) in o.seen.iter().filter(|(class, ids)| is_creature(class) && ids.contains_key(UNNAMED)) {
            if known.contains(class) && !every.iter().any(|(_, (s, _))| times(s, class, UNNAMED) > 0) {
                beasts.push(format!("{} {class} it does not say which of, as stock always does ({})", ids[UNNAMED], run.name));
            }
        }
        let new = new_kinds(o, None);
        if new.len() > odd_kinds {
            beasts.push(format!("{}, which stock never shows; its recordings differ by {odd_kinds} ({})", new.join(", "), run.name));
        }
        for (of, n) in in_all(o) {
            let allowed = at_most.get(&of).copied().unwrap_or(0);
            if n > allowed {
                things.push(format!("{n} {of} of every kind, stock at most {allowed} ({})", run.name));
            }
        }
    }
    sheet.not(format!("shows no creature stock never shows ({name})"), &runs, beasts);
    sheet.not(format!("shows no other thing stock never shows ({name})"), &runs, things);
    // What the survivor and the world have to say about themselves: nothing of a kind stock never mentions.
    let mentions = |v: &View| -> BTreeSet<(String, String)> {
        let single = |ids: &BTreeMap<String, Vec<WireValue>>| ids.keys().any(|id| ["me", "the", "mine"].contains(&id.as_str()));
        v.state.iter().filter(|(_, ids)| single(ids)).map(|((class, prop), _)| (class.clone(), prop.clone())).collect()
    };
    let said: Vec<BTreeSet<(String, String)>> = takes.iter().map(|(_, (s, _))| mentions(s)).collect();
    let odd = |mine: &BTreeSet<(String, String)>, but: Option<usize>| -> Vec<String> {
        mine.iter().filter(|m| !said.iter().enumerate().any(|(k, s)| Some(k) != but && s.contains(m))).map(|(c, p)| format!("{c}.{p}")).collect()
    };
    let allowed = if takes.len() < 2 { 0 } else { (0..takes.len()).map(|k| odd(&said[k], Some(k)).len()).max().unwrap_or(0) };
    let bad = takes.iter().filter_map(|(run, (_, o))| {
        let odd = odd(&mentions(o), None);
        (odd.len() > allowed).then(|| format!("{} stock never mentions, such as {}; stock's recordings differ by {allowed} ({})", odd.len(), odd[0], run.name))
    }).collect();
    sheet.not(format!("mentions nothing stock never mentions ({name})"), &runs, bad);
    let mut most_of: BTreeMap<&String, usize> = BTreeMap::new();
    for (whose, n) in takes.iter().flat_map(|(_, (s, _))| &s.unreadable) {
        let m = most_of.entry(whose).or_default();
        *m = (*m).max(*n);
    }
    let bad = takes.iter().flat_map(|(run, (_, o))| o.unreadable.iter().map(move |(w, n)| (run, w, n))).filter_map(|(run, whose, n)| {
        let known = most_of.get(whose).copied().unwrap_or(0);
        (*n > known).then(|| format!("{n} from {whose}, stock at most {known} ({})", run.name))
    }).collect();
    sheet.not(format!("sends nothing unreadable ({name})"), &runs, bad);
}

fn alike(a: &[WireValue], b: &[WireValue]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
}

/// What stock gave one property in each recording, worked out once for all the builds and recordings held against it.
struct Told<'a> {
    stock: Vec<&'a Vec<WireValue>>,
    /// The last thing each of those recordings says.
    ends: Vec<&'a WireValue>,
    /// Every recording says the same, so a build has to.
    set: bool,
    range: Option<Range>,
    /// Each value written out -> itself, and how often each recording says it.
    said: HashMap<String, (&'a WireValue, Vec<usize>)>,
    /// How many values each recording of stock has that no other does.
    own: Vec<usize>,
    /// How many such values a build may have.
    allowed: usize,
    /// The recordings are alike but for how often the value was sent by their end, which is luck. Its first change is not.
    uncounted: bool,
    /// The machine's own timing: a replay's clock never comes late, so ours only has to stay where stock's is.
    timed: bool,
    /// The floor of a creature that stock itself sends off one and back again: which one it is on at the end is when the
    /// recording stopped.
    paces: bool,
    /// For how long stock had a creature in view at most, ms, and how many places of its own it said per ms then. Two takes do not show
    /// how long one stays in view: ours may stay longer, and say new places as often as stock's and no oftener.
    walks: Option<(u64, f64)>,
}

impl<'a> Told<'a> {
    fn of(stock: Vec<&'a Vec<WireValue>>, ends: Vec<&'a WireValue>, uncounted: bool) -> Self {
        let set = !uncounted && stock.iter().all(|s| alike(s, stock[0]));
        let range = if set { None } else { Range::of(stock.iter().flat_map(|s| s.iter()).chain(ends.iter().copied())) };
        let mut told = Self { set, range, said: HashMap::new(), own: Vec::new(), allowed: 0, uncounted, timed: false, paces: false, walks: None, stock, ends };
        if told.set || told.range.is_some() {
            return told;
        }
        for (k, s) in told.stock.iter().enumerate() {
            for v in s.iter() {
                told.said.entry(whole(v)).or_insert_with(|| (v, vec![0; told.stock.len()])).1[k] += 1;
            }
        }
        let own = |k: usize| told.said.iter().filter(|(text, (v, times))| times[k] > 0 && !told.known(text, v, Some(k))).map(|(_, (_, times))| times[k]).sum();
        told.own = (0..told.stock.len()).map(own).collect();
        told.allowed = told.own.iter().copied().max().unwrap_or(0);
        told
    }

    /// Whether one of stock's recordings leaves a value and comes back to it.
    fn comes_back(&self) -> bool {
        self.stock.iter().any(|s| s.iter().enumerate().any(|(k, v)| s[..k].iter().rposition(|w| same(v, w)).is_some_and(|i| s[i..k].iter().any(|w| !same(v, w)))))
    }

    /// Two takes of a scene do not show the most stock ever says, no more than they show how far a decimal goes: a build may say as
    /// many more as they are apart. `scenes` are those of `stock`, in its order.
    fn vary(&mut self, scenes: &[String]) {
        let mut of: BTreeMap<&String, (usize, usize)> = BTreeMap::new();
        for (scene, own) in scenes.iter().zip(&self.own).filter(|(scene, _)| !scene.is_empty()) {
            let (lo, hi) = of.entry(scene).or_insert((*own, *own));
            (*lo, *hi) = ((*lo).min(*own), (*hi).max(*own));
        }
        self.allowed += of.values().map(|(lo, hi)| hi - lo).max().unwrap_or(0);
    }

    /// Whether a recording other than `but` says this too, or a decimal as good as the same.
    fn known(&self, text: &str, v: &WireValue, but: Option<usize>) -> bool {
        let by_other = |times: &[usize]| times.iter().enumerate().any(|(k, n)| *n > 0 && Some(k) != but);
        let exact = matches!(v, WireValue::Str(_) | WireValue::Bool(_) | WireValue::Guid(_));
        self.said.get(text).is_some_and(|(_, times)| by_other(times)) || (!exact && self.said.values().any(|(s, times)| by_other(times) && same(s, v)))
    }

    /// What is wrong with the first value a build gave it, where the rest is chance.
    fn begins_wrong(&self, ours: &[WireValue]) -> Option<String> {
        let got = ours.first()?;
        let firsts: Vec<&WireValue> = self.stock.iter().filter_map(|s| s.first()).collect();
        let fits = firsts.iter().any(|v| same(got, v)) || (!firsts.iter().all(|v| same(v, firsts[0])) && Range::of(firsts.iter().copied()).is_none_or(|r| r.holds(got)));
        (!fits).then(|| format!("starts as {}, stock {}", got.display_short(), firsts.first().map_or(String::new(), |v| v.display_short())))
    }

    /// Learns how often a creature moves from the recording that had it in view the longest. `spans` are those of `stock`, in its order.
    fn walks(&mut self, spans: &[u64]) {
        self.walks = spans.iter().zip(&self.own).max_by_key(|(span, _)| **span).filter(|(span, _)| **span >= SHOWS_ITS_PACE_MS).map(|(span, own)| (*span, *own as f64 / *span as f64));
    }

    /// How many values of its own a build may give it, having had it in view for `span` ms.
    fn may_say(&self, span: u64) -> usize {
        self.walks.filter(|(longest, _)| span > *longest).map_or(self.allowed, |(_, pace)| self.allowed.max((pace * span as f64).ceil() as usize))
    }

    /// What is wrong with the values a build gave it over `span` ms, the last of which it said as `ended`.
    fn wrong(&self, ours: &[WireValue], ended: &WireValue, span: u64) -> Option<String> {
        let list = |v: &[WireValue]| v.iter().take(4).map(WireValue::display_short).collect::<Vec<_>>().join(", then ") + if v.len() > 4 { ", ..." } else { "" };
        let stock = &self.stock;
        if self.set && !self.timed {
            return (!alike(ours, stock[0])).then(|| format!("is {}, stock {}", list(ours), list(stock[0])));
        }
        // Stock differs from itself: what it still agrees on is held, and the rest has to stay where stock's values are.
        let mut held: Vec<(&str, fn(&[WireValue]) -> Option<&WireValue>)> = vec![("starts", <[WireValue]>::first), ("ends", <[WireValue]>::last)];
        if self.uncounted { held.push(("goes on", |v| v.get(1))) }
        for (when, of) in held.into_iter().filter(|_| !self.timed) {
            let (Some(want), Some(got)) = (of(stock[0]), of(ours)) else { continue };
            // Each of stock's is as right as the first: two that are only just the same leave ours the room between them.
            if stock.iter().all(|s| of(s).is_some_and(|v| same(v, want))) && !stock.iter().filter_map(|s| of(s)).any(|v| same(got, v))
                // Where a recording ends is no mistake if a stock one ends there too.
                && !(when == "ends" && self.ends.iter().any(|v| same(ended, v)))
                // Nor on another floor that stock stands a pacing creature on. In the air is no floor.
                && !(when == "ends" && self.paces && !matches!(got, WireValue::Str(s) if s == "none") && stock.iter().any(|s| s.iter().any(|v| same(got, v)))) {
                return Some(format!("{when} as {}, stock {}", got.display_short(), want.display_short()));
            }
        }
        if let Some(range) = &self.range {
            let out = ours.iter().find(|v| !range.holds(v))?;
            return Some(format!("becomes {}, stock {}", out.display_short(), range.say()));
        }
        let mut seen: HashMap<String, bool> = HashMap::new();
        let odd: Vec<&WireValue> = ours.iter().filter(|v| {
            let text = whole(v);
            !*seen.entry(text).or_insert_with_key(|text| self.known(text, v, None))
        }).collect();
        (odd.len() > self.may_say(span)).then(|| format!("becomes {}, which stock never says", odd[0].display_short()))
    }
}

/// What those things say about themselves, from first to last. The survivor's own state counts property by property.
/// Nothing a scene does has happened yet when its player joins: a value that starts differently from one recording of the
/// same saved world to the next (the clock, how long the server has been up) is held to what all of them show, not to one scene's.
fn stated(takes: &[Take], world: &[Take], excused: &[BTreeSet<Who>], roamers: &BTreeSet<Who>, every: &[Take], mishaps: &HashMap<String, BTreeMap<Who, BTreeSet<Mishap>>>, sheet: &mut Sheet) {
    let keys: BTreeSet<&(String, String)> = takes.iter().flat_map(|(_, (s, _))| s.state.keys()).collect();
    for key in keys {
        let (class, prop) = key;
        // As a player leaves a tribe, stock sends these from memory nothing ever set: -903235136 in one recording and
        // -1029226672 in the next, where the settings go from 0 to 3. Only another wrong number could match them.
        if prop.starts_with("MyTribeData.TribeGovern_") {
            continue;
        }
        fn get<'a>(v: &'a View, key: &(String, String), id: &String) -> Option<&'a Vec<WireValue>> { v.state.get(key)?.get(id) }
        fn end<'a>(v: &'a View, key: &(String, String), id: &String) -> Option<&'a WireValue> { v.ended.get(key)?.get(id) }
        let ids: BTreeSet<&String> = takes.iter().filter_map(|(_, (s, _))| s.state.get(key)).flat_map(|m| m.keys()).collect();
        for id in ids {
            let stock: Vec<&Vec<WireValue>> = takes.iter().filter_map(|(_, (s, _))| get(s, key, id)).collect();
            if !most(stock.len(), takes.len()) {
                continue;
            }
            let everywhere: Vec<&Vec<WireValue>> = world.iter().filter_map(|(_, (s, _))| get(s, key, id)).collect();
            // Stock does not say which creature an unnamed one is, so two of them may be two animals. Where its own differ, ours has
            // to say something, and what it says is not compared.
            let differs = id == UNNAMED && is_creature(class) && {
                let mut said = everywhere.iter().flat_map(|s| s.iter());
                let first = said.next();
                said.any(|v| first.is_some_and(|f| !same(f, v)))
            };
            let set = everywhere.iter().all(|s| s.first().zip(everywhere[0].first()).is_some_and(|(a, b)| same(a, b)));
            let decimal = Range::of(everywhere.iter().flat_map(|s| s.iter())).is_some();
            // In how many scenes stock's own takes differ. One alone could be the player's doing.
            let scenes_that = |takes: &[Take], differ: &dyn Fn(&[WireValue], &[WireValue]) -> bool| {
                let mut said: BTreeMap<String, Vec<&Vec<WireValue>>> = BTreeMap::new();
                for (run, (s, _)) in takes.iter().filter(|(run, _)| !scene(&run.name).is_empty()) {
                    if let Some(v) = get(s, key, id) { said.entry(scene(&run.name)).or_default().push(v); }
                }
                said.values().filter(|e| e.iter().any(|v| differ(v, e[0]))).count()
            };
            // Where a walk leads is chance: a creature that stock sends over a rock in one take and past it in the next, in two scenes
            // or more, is held to what all of them show. That both takes of another scene are alike is luck. A decimal has its range.
            let strays = is_creature(class) && id != UNNAMED && !decimal && scenes_that(world, &|a, b| !alike(a, b)) >= 2;
            // Nor does a creature always come to say a thing: what stock leaves out in one take and says in the other, in two scenes or
            // more, with the creature in view in both.
            let unsaid = is_creature(class) && id != UNNAMED && {
                let mut said: BTreeMap<String, BTreeSet<bool>> = BTreeMap::new();
                for (run, (s, _)) in world.iter().filter(|(run, (s, _))| !scene(&run.name).is_empty() && times(s, class.split('/').next().unwrap_or(class), id) > 0) {
                    said.entry(scene(&run.name)).or_default().insert(get(s, key, id).is_some());
                }
                said.values().filter(|e| e.len() == 2).count() >= 2
            };
            // How often a decimal that keeps moving is sent before a recording ends is as much luck.
            let uncounted = set && decimal && stock.iter().all(|s| alike(s, stock[0])) && scenes_that(every, &|a, b| a.len() != b.len()) >= 2;
            // Which way a creature heads is drawn from the whole circle, and two recordings of a world do not show how wide that is.
            let heads = is_creature(class) && id != UNNAMED && prop == "LastMovementDesiredRotation" && !set;
            let from: &[Take] = if heads { every } else if set && !strays && !uncounted { takes } else { world };
            let said = from.iter().filter_map(|(_, (s, _))| get(s, key, id)).collect();
            let mut stock = Told::of(said, from.iter().filter_map(|(_, (s, _))| end(s, key, id)).collect(), uncounted);
            // Where each recording says the same there is nothing to vary.
            if !stock.set && !heads {
                stock.vary(&world.iter().filter(|(_, (s, _))| get(s, key, id).is_some()).map(|(run, _)| scene(&run.name)).collect::<Vec<_>>());
            }
            let span = |v: &View| v.moved.get(&(class.clone(), id.clone())).map_or(0, |(from, to)| to - from);
            if prop == MOVES_TO && is_creature(class) && id != UNNAMED && !stock.set {
                stock.walks(&from.iter().filter(|(_, (s, _))| get(s, key, id).is_some()).map(|(_, (s, _))| span(s)).collect::<Vec<_>>());
            }
            stock.timed = prop == "ServerFramerate";
            stock.paces = is_creature(class) && id != UNNAMED && prop == "ReplicatedBasedMovement.MovementBase" && stock.comes_back();
            // A thing's parts are called `<its class>/<part>`.
            let whose = (class.split('/').next().unwrap_or(class).to_string(), id.clone());
            let bad = takes.iter().zip(excused).filter(|((_, (s, _)), _)| get(s, key, id).is_some()).filter_map(|((run, (_, o)), excused)| {
                let why = match get(o, key, id) {
                    None if unsaid || excused.contains(&whose) => None,
                    None => Some("never sent".to_string()),
                    Some(_) if differs => None,
                    // What a chance bite or fall leads to is chance too. What it was like before is not.
                    Some(ours) => {
                        let had = mishaps.get(&run.name).and_then(|m| m.get(&whose));
                        let excused = had.is_some_and(|had| had.contains(&Mishap::Hurt) || had.contains(&Mishap::Killed) || (prop == "ReplicatedMovementMode" && had.contains(&Mishap::Falls)));
                        if excused { stock.begins_wrong(ours) } else { stock.wrong(ours, end(o, key, id)?, if prop == MOVES_TO { span(o) } else { 0 }) }
                    }
                };
                why.map(|w| format!("{prop} of {id} {w} ({})", run.name))
            }).collect();
            let single = id == "me" || id == "the" || id == "mine";
            let name = if single { format!("state {class}.{}", property(prop)) } else { format!("state {class}") };
            if roamers.contains(&whose) { sheet.add_chance(name, bad) } else { sheet.add(name, bad) }
        }
    }
}

type Reply<'a> = (&'a String, &'a Args);

/// Something the player did, not joining or walking.
fn is_action(request: &str) -> bool {
    !MOVES.contains(&request) && !JOINING.contains(&request)
}

/// Joining, one feature per call the server makes: every call stock makes on most joins, as often and with the same decimals.
fn joined(takes: &[Take], sheet: &mut Sheet) {
    let until = |v: &View| v.requests.iter().find(|(_, n)| is_action(n)).map_or(u64::MAX, |r| r.0 - EARLY_MS);
    itemised(takes, &until, sheet);
    // A call without its decimals -> the decimals it had each time.
    type Calls = BTreeMap<(String, String), Vec<Vec<(String, WireValue)>>>;
    let part = |v: &View| -> Calls {
        let (end, mut m) = (until(v), Calls::new());
        for (_, class, n, args) in v.calls.iter().filter(|c| c.0 < end) {
            let (exact, decimals): (Args, Args) = args.iter().cloned().partition(|(_, v)| !matches!(v, WireValue::Float(_)));
            let exact: Vec<String> = exact.iter().map(|(k, v)| format!("{k}={}", whole(v))).collect();
            m.entry((format!("{}.{n}", class.split('/').next().unwrap_or(class)), exact.join(" "))).or_default().push(decimals);
        }
        m
    };
    let parts: Vec<(Calls, Calls)> = takes.iter().map(|(_, (s, o))| (part(s), part(o))).collect();
    let known: BTreeSet<&(String, String)> = parts.iter().flat_map(|(s, _)| s.keys()).collect();
    for call in &known {
        let stock: Vec<&Vec<Args>> = parts.iter().filter_map(|(s, _)| s.get(*call)).collect();
        if !most(stock.len(), parts.len()) || stock.iter().any(|c| c.len() != stock[0].len()) {
            continue;
        }
        let mut bad = Vec::new();
        for ((s, o), (run, _)) in parts.iter().zip(takes) {
            if !s.contains_key(*call) {
                continue;
            }
            let ours = o.get(*call).map_or(&[][..], Vec::as_slice);
            if ours.len() != stock[0].len() {
                bad.push(format!("({}) made {} time(s), stock {} ({})", call.1.chars().take(90).collect::<String>(), ours.len(), stock[0].len(), run.name));
                continue;
            }
            for (k, args) in ours.iter().enumerate() {
                for (a, (name, v)) in args.iter().enumerate() {
                    let range = Range::of(stock.iter().filter_map(|c| c[k].get(a)).map(|(_, v)| v));
                    if let Some(r) = range.filter(|r| !r.holds(v)) {
                        bad.push(format!("{name} is {}, stock {} ({})", v.display_short(), r.say(), run.name));
                    }
                }
            }
        }
        sheet.add(format!("joining {}", call.0), bad);
    }
}

/// The same calls by their name and the item they are about, for those that never say quite the same twice: an item made for
/// this join has a new number every time, and everything else about it is still held.
fn itemised(takes: &[Take], until: &dyn Fn(&View) -> u64, sheet: &mut Sheet) {
    type Calls = BTreeMap<(String, String), Vec<Args>>;
    let part = |v: &View| -> Calls {
        let (end, mut m) = (until(v), Calls::new());
        for (_, class, n, args) in v.calls.iter().filter(|c| c.0 < end) {
            m.entry((format!("{}.{n}", class.split('/').next().unwrap_or(class)), about(args).to_string())).or_default().push(args.clone());
        }
        m
    };
    let parts: Vec<(Calls, Calls)> = takes.iter().map(|(_, (s, o))| (part(s), part(o))).collect();
    let known: BTreeSet<&(String, String)> = parts.iter().flat_map(|(s, _)| s.keys()).collect();
    for call in known {
        let stock: Vec<&Vec<Args>> = parts.iter().filter_map(|(s, _)| s.get(call)).collect();
        if !most(stock.len(), parts.len()) || stock.iter().any(|c| c.len() != stock[0].len()) {
            continue;
        }
        // Where stock says the same things in another order each time, the order is chance and the things are not.
        let sorted = |c: &[Args]| -> Vec<String> {
            let mut all: Vec<String> = c.iter().map(|args| args.iter().map(|(k, v)| format!("{k} {}", whole(v))).collect::<Vec<_>>().join(", ")).collect();
            all.sort();
            all
        };
        let things = sorted(stock[0]);
        let any_order = stock.iter().any(|c| c.iter().zip(stock[0]).any(|(a, b)| a != b)) && stock.iter().all(|c| sorted(c) == things);
        let mut bad = Vec::new();
        for ((s, o), (run, _)) in parts.iter().zip(takes) {
            if !s.contains_key(call) {
                continue;
            }
            let ours = o.get(call).map_or(&[][..], Vec::as_slice);
            if ours.len() != stock[0].len() {
                bad.push(format!("{} made {} time(s), stock {} ({})", call.1, ours.len(), stock[0].len(), run.name));
                continue;
            }
            if any_order {
                let mut left = sorted(ours);
                for thing in &things {
                    match left.iter().position(|l| l == thing) {
                        Some(at) => { left.remove(at); }
                        None => bad.push(format!("{} never says {thing} ({})", call.1, run.name)),
                    }
                }
                continue;
            }
            for (k, args) in ours.iter().enumerate() {
                for (name, v) in args {
                    let said: Vec<&WireValue> = stock.iter().filter_map(|c| c[k].iter().find(|(n, _)| n == name)).map(|(_, v)| v).collect();
                    let agreed = said.len() == stock.len() && said.iter().all(|s| same(s, said[0]));
                    let wrong = if agreed { !same(v, said[0]) } else { Range::of(said.iter().copied()).is_some_and(|r| !r.holds(v)) };
                    if wrong {
                        bad.push(format!("{} {name} is {}, stock {} ({})", call.1, v.display_short(), said[0].display_short(), run.name));
                    }
                }
            }
        }
        sheet.add(format!("joining {}", call.0), bad);
    }
}

/// A value in full, however long.
pub fn whole(v: &WireValue) -> String {
    match v {
        WireValue::Array(a) => format!("[{}]", a.iter().map(whole).collect::<Vec<_>>().join(",")),
        WireValue::Str(s) => format!("{s:?}"),
        other => other.display_short(),
    }
}

/// What tells a player that their shot has struck. It comes when the shot has flown there, which is no answer to what they pressed by then.
/// @derived ShooterGameServer.pdb AShooterPlayerController::PlayHitMarkerCharacter, PlayHitMarkerStructure, PlayHitMarkerStructureAlly
const STRIKES: [&str; 3] = ["PlayHitMarkerCharacter", "PlayHitMarkerStructure", "PlayHitMarkerStructureAlly"];

/// When a call counts as said. A creature stands nearer in one recording than in the next, so a shot strikes before the trigger is let go
/// or after: either way it counts with the release of that shot.
fn counts_at(v: &View, t: u64, call: &str) -> u64 {
    if !STRIKES.contains(&call) { return t }
    let Some(shot) = v.requests.iter().rposition(|(at, n)| *at <= t && n == "ServerFireProjectile") else { return t };
    // Another pull of the trigger before it struck: a blow of its own, for all anyone can tell.
    let after = &v.requests[shot + 1..];
    if after.iter().any(|(at, n)| *at <= t && n == "ServerStartFire") { return t }
    after.iter().find(|(_, n)| ["ServerStopFire", "ServerStartFire", "ServerFireProjectile"].contains(&n.as_str())).filter(|(_, n)| n == "ServerStopFire").map_or(t, |(at, _)| *at)
}

/// The calls that answer the `nth` time the player made `request`; None when it was never made.
fn replies<'a>(v: &'a View, polls: &BTreeSet<String>, request: &str, nth: usize) -> Option<Vec<Reply<'a>>> {
    let acts: Vec<&(u64, String)> = v.requests.iter().filter(|(_, n)| is_action(n) && !polls.contains(n)).collect();
    let at = acts.iter().enumerate().filter(|(_, (_, n))| n == request).nth(nth)?.0;
    let first = (1..=at).rev().find(|k| acts[*k].0 > acts[k - 1].0 + BURST_MS).unwrap_or(0);
    let next = (at + 1..acts.len()).find(|k| acts[*k].0 > acts[k - 1].0 + BURST_MS);
    let from = acts[first].0.saturating_sub(EARLY_MS);
    let until = next.map_or(u64::MAX, |k| acts[k].0 - EARLY_MS).min(acts[next.map_or(acts.len(), |k| k) - 1].0 + REPLY_MS);
    Some(v.calls.iter().filter(|(t, _, n, _)| (from..until).contains(&counts_at(v, *t, n))).map(|(_, _, n, a)| (n, a)).collect())
}

/// What the player's game asks over and over while a screen is open. One answer now and then serves them all, so they are
/// judged by how many come in all, and end nobody else's replies.
fn polls(v: &View) -> BTreeSet<String> {
    let mut at: BTreeMap<&String, Vec<u64>> = BTreeMap::new();
    for (t, n) in v.requests.iter().filter(|(_, n)| is_action(n)) {
        at.entry(n).or_default().push(*t);
    }
    at.into_iter().filter(|(_, t)| t.len() >= 20 && {
        let mut gaps: Vec<u64> = t.windows(2).map(|w| w[1] - w[0]).collect();
        gaps.sort();
        gaps[gaps.len() / 2] < BURST_MS
    }).map(|(n, _)| n.clone()).collect()
}

/// How many of each call came while `request` was being asked over and over, but for those another request is answered with.
fn polled<'a>(v: &'a View, request: &str, others: &BTreeSet<String>) -> BTreeMap<&'a String, usize> {
    let mut asked = v.requests.iter().filter(|(_, n)| n == request).map(|r| r.0);
    let (mut m, Some(from)) = (BTreeMap::new(), asked.next()) else { return BTreeMap::new() };
    let until = asked.next_back().unwrap_or(from) + REPLY_MS;
    for (_, _, n, _) in v.calls.iter().filter(|(t, _, n, _)| *t + EARLY_MS >= from && *t < until && !others.contains(n)) {
        *m.entry(n).or_default() += 1;
    }
    m
}

/// What each request is answered with: the same calls with the same arguments, nothing missing and nothing extra. A request
/// stock never answers is no feature, because silence would match it; what a build says to one is returned.
fn answered(sessions: &[&Session], views: &[Pair], sheet: &mut Sheet) -> Vec<String> {
    let mut asked: Vec<(usize, String, usize)> = Vec::new();
    let polls: BTreeSet<String> = views.iter().flat_map(|(s, _)| polls(s)).collect();
    for (i, (s, _)) in views.iter().enumerate() {
        let mut count: HashMap<&String, usize> = HashMap::new();
        for (_, n) in s.requests.iter().filter(|(_, n)| is_action(n) && !polls.contains(n)) {
            let c = count.entry(n).or_default();
            asked.push((i, n.clone(), *c));
            *c += 1;
        }
    }
    // An argument stock itself fills differently from one recording to the next: decimals must stay in its range (None: they
    // have none), anything else is not compared.
    let mut varies: HashMap<(String, String), Option<Range>> = HashMap::new();
    let mut values: HashMap<(String, String), Vec<WireValue>> = HashMap::new();
    let mut example: HashMap<(String, String, usize), Args> = HashMap::new();
    let mut heard: BTreeSet<String> = BTreeSet::new();
    let feature = |i: usize, name: &str| format!("answers {name} ({})", label(&sessions[i].name));
    for (i, name, nth) in &asked {
        let mut turn: HashMap<String, usize> = HashMap::new();
        for (call, args) in replies(&views[*i].0, &polls, name, *nth).unwrap_or_default() {
            heard.insert(feature(*i, name));
            let call = format!("{call} {}", about(args));
            let k = turn.entry(call.clone()).or_default();
            let first = example.entry((name.clone(), call.clone(), *k)).or_insert_with(|| args.clone());
            *k += 1;
            for (a, v) in args {
                values.entry((call.clone(), a.clone())).or_default().push(v.clone());
                if first.iter().find(|(n, _)| n == a).is_none_or(|(_, f)| !same(f, v)) {
                    varies.insert((call.clone(), a.clone()), None);
                }
            }
        }
    }
    for (key, range) in &mut varies {
        *range = Range::of(&values[key]);
    }
    let fits = |call: &str, arg: &str, x: &WireValue, y: &WireValue| match varies.get(&(call.to_string(), arg.to_string())) {
        None => same(x, y),
        Some(None) => true,
        Some(Some(range)) => range.holds(x),
    };
    let equal = |call: &String, ours: &Args, stock: &Args| {
        let call = format!("{call} {}", about(stock));
        ours.len() == stock.len() && ours.iter().zip(stock).all(|((a, x), (b, y))| {
            a == b && fits(&call, a, x, y)
        })
    };
    // Which of several blows brings out the flint is chance. What stock says as often in every take of a scene, but not after the
    // same one of several like requests, is asked for once over them all.
    let mut runs: BTreeMap<String, BTreeMap<usize, Vec<BTreeMap<String, usize>>>> = BTreeMap::new();
    for (i, name, nth) in asked.iter().filter(|(i, ..)| !scene(&sessions[*i].name).is_empty()) {
        let mut said = BTreeMap::new();
        for (call, args) in replies(&views[*i].0, &polls, name, *nth).unwrap_or_default() {
            *said.entry(format!("{call} {}", about(args))).or_default() += 1;
        }
        runs.entry(feature(*i, name)).or_default().entry(*i).or_default().push(said);
    }
    let mut wanders: BTreeSet<(String, String)> = BTreeSet::new();
    for (feature, takes) in runs {
        let calls: BTreeSet<&String> = takes.values().flatten().flat_map(|said| said.keys()).collect();
        for call in calls {
            let after: Vec<Vec<usize>> = takes.values().map(|t| t.iter().map(|said| said.get(call).copied().unwrap_or(0)).collect()).collect();
            let total = |t: &Vec<usize>| t.iter().sum::<usize>();
            if after.iter().any(|t| *t != after[0]) && after.iter().all(|t| t.len() == after[0].len() && total(t) == total(&after[0])) {
                wanders.insert((feature.clone(), call.clone()));
            }
        }
    }
    // What the player asked in one take of a scene and not in the other, nothing shows that stock would answer so again: a dart hit a
    // dodo where it had happened to walk, and all the taming hangs on that.
    let once = |i: usize, name: &String| {
        let of = scene(&sessions[i].name);
        let takes: Vec<usize> = (0..sessions.len()).filter(|k| !of.is_empty() && scene(&sessions[*k].name) == of).collect();
        takes.len() > 1 && takes.iter().filter(|k| views[**k].0.requests.iter().any(|(_, n)| n == name)).count() < 2
    };
    let mut extra = Vec::new();
    for (i, name, nth) in &asked {
        if once(*i, name) {
            continue;
        }
        let feature = feature(*i, name);
        let roams = |(call, args): &Reply| wanders.contains(&(feature.clone(), format!("{call} {}", about(args))));
        // What wanders is asked for with the first of them.
        let gather = |v| -> Option<Vec<Reply>> {
            let mut said = replies(v, &polls, name, *nth)?;
            said.retain(|r| !roams(r));
            if *nth == 0 {
                let every = asked.iter().filter(|(j, n, _)| j == i && n == name).filter_map(|(.., nth)| replies(v, &polls, name, *nth));
                said.extend(every.flatten().filter(|r| roams(r)));
            }
            Some(said)
        };
        let want = gather(&views[*i].0).unwrap_or_default();
        let got = gather(&views[*i].1);
        if !heard.contains(&feature) {
            extra.extend(got.unwrap_or_default().iter().map(|(n, _)| format!("{n} after {name} ({})", sessions[*i].name)));
            continue;
        }
        let Some(mut left) = got else {
            sheet.add(feature, vec!["the request could not be made: what it acts on was never sent".into()]);
            continue;
        };
        let mut bad = Vec::new();
        for (call, args) in &want {
            match left.iter().position(|(n, a)| n == call && equal(call, a, args)) {
                Some(h) => {
                    left.remove(h);
                }
                None => bad.push(match left.iter().find(|(n, a)| n == call && about(a) == about(args)) {
                    None => format!("no {call} {}", about(args)),
                    Some((_, a)) => format!("no matching {call} {}{}", about(args), args.iter().find_map(|(k, y)| {
                        let x = &a.iter().find(|(n, _)| n == k)?.1;
                        (!fits(&format!("{call} {}", about(args)), k, x, y)).then(|| format!(": {k} is {}, stock {}", x.display_short(), y.display_short()))
                    }).unwrap_or_default()),
                }),
            }
        }
        bad.extend(left.iter().map(|(n, _)| format!("extra {n}")));
        sheet.add(feature, bad);
    }
    // What answers a request of its own is not the poll's.
    let mut others: BTreeSet<String> = BTreeSet::new();
    for (i, name, nth) in &asked {
        others.extend(replies(&views[*i].0, &polls, name, *nth).unwrap_or_default().iter().map(|(n, _)| (*n).clone()));
    }
    for poll in &polls {
        // An answer another request can have too is still the poll's when it comes more often than those ask for it.
        let own: BTreeSet<String> = views.iter().flat_map(|(s, _)| polled(s, poll, &BTreeSet::new()).into_keys().cloned()).collect();
        let shared: BTreeSet<String> = own.intersection(&others).cloned().collect();
        let only = if shared.len() == own.len() { &BTreeSet::new() } else { &shared };
        for (s, (stock, ours)) in sessions.iter().zip(views).filter(|(_, (s, _))| s.requests.iter().any(|(_, n)| n == poll)) {
            let (want, got) = (polled(stock, poll, only), polled(ours, poll, only));
            if want.is_empty() {
                continue;
            }
            // One more or less: where in its own beat the server was when the screen opened.
            let names: BTreeSet<&&String> = want.keys().chain(got.keys()).collect();
            let bad = names.into_iter().map(|n| (n, want.get(*n).copied().unwrap_or(0), got.get(*n).copied().unwrap_or(0)))
                .filter(|(_, w, g)| w.abs_diff(*g) > 1 || (*w > 0) != (*g > 0))
                .map(|(n, w, g)| format!("{n} {g} time(s) in all, stock {w} ({})", s.name)).collect();
            sheet.add(format!("answers {poll} ({})", label(&s.name)), bad);
        }
    }
    extra
}

fn far(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f64>().sqrt()
}

/// Where the player's own game said they were, by the move's time.
fn said(events: &[WireEvent]) -> BTreeMap<u64, [f64; 3]> {
    events.iter().filter(|e| e.dir == WireDir::C2S && e.kind == "rpc" && e.name.as_deref().is_some_and(|n| n.starts_with("ServerMove")))
        .filter_map(|e| Some((number(&e.args, "TimeStamp")?.to_bits(), place(&e.args, "ClientLoc")?))).collect()
}

/// Two recordings are at the same place when this near, cm. Moving a player further than this is no matter of a move sooner or later.
const SAME_PLACE: f64 = 25.0;
/// How long after such a place the player may still be off by as much, s: the recorded one went on from where stock put them.
const SETTLES_S: f64 = 2.0;

/// How far from where it has a player stock lets them be, cm (`AGameNetworkManager`, `MAXPOSITIONERRORSQUARED` 9).
const LETS_BE: f64 = 3.0;

/// A move is told to the hundredth of a centimetre: a replayed one further than this from its recording was sent elsewhere.
const ELSEWHERE: f64 = 0.1;

/// How near `p` is to the straight way from `a` to `b`.
fn from_way(p: &[f64; 3], a: &[f64; 3], b: &[f64; 3]) -> f64 {
    let dot = |x: &[f64; 3], y: &[f64; 3]| (0..3).map(|k| (x[k] - a[k]) * (y[k] - a[k])).sum::<f64>();
    let along = if dot(b, b) > 0.0 { (dot(p, b) / dot(b, b)).clamp(0.0, 1.0) } else { 0.0 };
    far(p, &std::array::from_fn(|k| a[k] + along * (b[k] - a[k])))
}

/// The places where stock moves a walking player back, and elsewhere lets them walk through that very point: where, and how far back.
/// On the edge of a rock or a foundation, whether a foot is up or down on this move is decided by less than a millimetre.
fn toss_ups(takes: &[(BTreeMap<u64, [f64; 3]>, &View)]) -> Vec<([f64; 3], f64)> {
    let mut ways: Vec<([f64; 3], [f64; 3])> = Vec::new();
    for (said, stock) in takes {
        let moves: Vec<([f64; 3], bool)> = stock.path.iter().filter_map(|(t, to)| Some((*said.get(&t.to_bits())?, to.is_none()))).collect();
        ways.extend(moves.windows(2).filter(|w| w[0].1 && w[1].1 && far(&w[0].0, &w[1].0) < 2.0 * SAME_PLACE).map(|w| (w[0].0, w[1].0)));
    }
    takes.iter().flat_map(|(said, stock)| stock.path.iter().filter_map(|(t, to)| {
        let at = *said.get(&t.to_bits())?;
        let by = far(to.as_ref()?, &at);
        (by < SAME_PLACE && ways.iter().any(|(a, b)| from_way(&at, a, b) <= LETS_BE)).then_some((at, by))
    })).collect()
}

/// Walking: where the server had the player at every move, next to where stock had them.
fn walked(sessions: &[&Session], views: &[Pair], sheet: &mut Sheet) {
    // The ground is the same in all of them.
    let chance = toss_ups(&sessions.iter().zip(views).map(|(s, (stock, _))| (said(&s.stock), &**stock)).collect::<Vec<_>>());
    for (s, (stock, ours)) in sessions.iter().zip(views) {
        // A player who had to walk elsewhere to reach a creature that roamed elsewhere is on ground stock never said a word about:
        // those moves have no right answer here.
        let sent = said(&s.ours);
        let said = said(&s.stock);
        let mut allowed = (f64::NEG_INFINITY, 0.0);
        let at = |v: &View| -> BTreeMap<u64, [f64; 3]> {
            v.path.iter().filter_map(|(t, moved)| Some((t.to_bits(), (*moved).or_else(|| said.get(&t.to_bits()).copied())?))).collect()
        };
        let (want, got) = (at(stock), at(ours));
        // Stock lets a player be this far from where it has them before it moves them back.
        let free = stock.path.iter().filter_map(|(t, moved)| Some(far(&(*moved)?, said.get(&t.to_bits())?))).fold(f64::INFINITY, f64::min);
        let free = if free.is_finite() { free } else { 1.0 };
        let mut bad = Vec::new();
        for (t, p) in &got {
            let Some(truth) = want.get(t).or_else(|| said.get(t)) else { continue };
            if let (Some(a), Some(b)) = (sent.get(t), said.get(t)) && far(a, b) > ELSEWHERE { continue }
            let off = far(p, truth);
            let now = f64::from_bits(*t);
            let here = chance.iter().filter(|(at, _)| far(at, truth) < SAME_PLACE).map(|(_, by)| *by).fold(0.0, f64::max);
            if here > 0.0 { allowed = (now, here) }
            let slack = if now - allowed.0 <= SETTLES_S { allowed.1 * 1.05 } else { 0.0 };
            if off >= free.max(0.02) && off > slack {
                if std::env::var_os("TRUTH_WALK").is_some() { eprintln!("{} t={} off={off:.1} ours={p:?} truth={truth:?} stock_spoke={} ours_moved={}", s.name, f64::from_bits(*t), want.contains_key(t), ours.path.iter().any(|(x, m)| x.to_bits() == *t && m.is_some())); }
                bad.push(format!("{off:.0} cm from where stock has the player, {:.1} s in ({})", f64::from_bits(*t), s.name));
            }
        }
        let gap = |v: &BTreeMap<u64, [f64; 3]>, end: f64| {
            let mut last = 0.0;
            v.keys().map(|t| f64::from_bits(*t)).chain([end]).map(|t| { let g = t - last; last = t; g }).fold(0.0, f64::max)
        };
        let end = want.keys().next_back().map_or(0.0, |t| f64::from_bits(*t));
        let (a, b) = (gap(&want, end), gap(&got, end));
        if b > a * 1.5 + 0.1 {
            bad.push(format!("{b:.1} s without a word on where the player is, stock at most {a:.1} s ({})", s.name));
        }
        let n = bad.len();
        if n > 3 {
            bad.truncate(2);
            bad.push(format!("wrong at {n} of {} moves ({})", got.len(), s.name));
        }
        sheet.add(format!("walks ({})", label(&s.name)), bad);
    }
}

/// Whether every request had its target, and what was said out of turn.
fn quiet(sessions: &[&Session], views: &[Pair], extra: Vec<String>, sheet: &mut Sheet) {
    let all: Vec<&Session> = sessions.to_vec();
    for s in sessions {
        sheet.not(format!("every request reaches its target ({})", label(&s.name)), &[s], s.unsent.iter().cloned().collect());
    }
    let calls = |stock: bool| -> BTreeSet<String> {
        views.iter().flat_map(|(s, o)| if stock { &s.calls } else { &o.calls }).map(|c| c.2.clone()).collect()
    };
    sheet.not("makes no call stock never makes".into(), &all, calls(false).difference(&calls(true)).cloned().collect());
    sheet.not("makes no answer to what stock leaves unanswered".into(), &all, extra);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pacing_creature_may_end_on_any_floor_stock_stands_it_on() {
        let said = |floors: &[&str]| floors.iter().map(|f| WireValue::Str(f.to_string())).collect::<Vec<_>>();
        let (one, two) = (said(&["a", "b", "a"]), said(&["a", "none", "a", "c", "a"]));
        let mut stock = Told::of(vec![&one, &two], vec![&one[2], &two[4]], false);
        stock.paces = stock.comes_back();
        let ends = |floors: &[&str]| { let ours = said(floors); stock.wrong(&ours, ours.last().unwrap(), 0) };
        assert_eq!(ends(&["a", "b"]), None);
        assert!(ends(&["a", "none"]).is_some(), "left in the air");
        assert!(ends(&["a", "d"]).is_some(), "a floor stock never names");
        assert!(ends(&["b", "a"]).is_some(), "the start is still held");
    }
    #[test]
    fn a_creature_may_stay_in_view_longer_than_stock_s_but_not_move_oftener() {
        let walk = |at: &str, n: usize| (0..n).map(|k| WireValue::Str(format!("{at}{k}"))).collect::<Vec<_>>();
        // In view for 10 s and for 20 s, with a new place every half second.
        let (one, two) = (walk("one", 20), walk("two", 40));
        let mut stock = Told::of(vec![&one, &two], vec![&one[19], &two[39]], false);
        stock.walks(&[10_000, 20_000]);
        let ours = |stock: &Told, n: usize, span: u64| { let ours = walk("ours", n); stock.wrong(&ours, ours.last().unwrap(), span) };
        assert_eq!(ours(&stock, 40, 20_000), None);
        assert_eq!(ours(&stock, 400, 200_000), None, "ten times as long");
        assert!(ours(&stock, 41, 20_000).is_some(), "oftener, for as long");
        assert!(ours(&stock, 800, 200_000).is_some(), "longer, and twice as often");
        stock.walks(&[1_000, 2_000]);
        assert!(ours(&stock, 400, 200_000).is_some(), "stock's was gone too soon to tell");
    }
    #[test]
    fn a_shot_that_strikes_counts_with_its_release_however_long_it_flew() {
        let marks = |at: &[u64], request: &str, asked: &[(u64, &str)]| {
            let v = View {
                requests: asked.iter().map(|(t, n)| (*t, n.to_string())).collect(),
                calls: at.iter().map(|t| (*t, String::new(), "PlayHitMarkerCharacter".to_string(), Vec::new())).collect(),
                ..View::default()
            };
            replies(&v, &BTreeSet::new(), request, 0).unwrap().len()
        };
        let shot = [(1000, "ServerStartFire"), (1000, "ServerFireProjectile"), (1166, "ServerStopFire"), (1366, "ServerStartReload")];
        for flown in [1020, 1160, 1290, 2000] {
            assert_eq!((marks(&[flown], "ServerFireProjectile", &shot), marks(&[flown], "ServerStopFire", &shot), marks(&[flown], "ServerStartReload", &shot)), (0, 1, 0), "{flown}");
        }
        assert_eq!(marks(&[1020, 1290], "ServerStopFire", &shot), 2, "one too many is still seen");
        let blow = [(1000, "ServerStartFire"), (1500, "ServerStopFire")];
        assert_eq!(marks(&[1020], "ServerStartFire", &blow), 1, "a fist does not fly");
        let again = [(1000, "ServerFireProjectile"), (1100, "ServerStopFire"), (2000, "ServerStartFire"), (2600, "ServerStopFire")];
        assert_eq!(marks(&[2050], "ServerStartFire", &again), 1, "nor does the next blow belong to the last shot");
    }
}
