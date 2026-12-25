//! What counts as a feature, and when it matches. Stock decides both: a fact about the world is only held against a build
//! when the real server showed it in most recordings of the same save and never showed anything else.
use ark_server_net::wire_proxy::{WireDir, WireEvent, WireValue};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub struct Session {
    pub name: String,
    pub stock: Vec<WireEvent>,
    pub ours: Vec<WireEvent>,
    /// Why some recorded requests could not be sent, if any.
    pub unsent: Option<String>,
    pub note: String,
}

pub struct Feature {
    pub name: String,
    /// None: it matches.
    pub why: Option<String>,
}

/// Requests and replies of the movement stream; they are judged together, as walking.
const MOVES: [&str; 12] = [
    "ServerMove", "ServerMoveDual", "ServerMoveOld", "ServerMoveOnlyRotation", "ServerSetRunning", "ServerUpdateLevelVisibility",
    "ServerRequestActorItems", "ServerStayAlive", "ClientAckGoodMove", "ClientAdjustPosition", "ClientStayAlive",
    "RPCStayAlive",
];
/// What every client asks as it joins; the answers are judged together, as joining.
const JOINING: [&str; 10] = [
    "ServerReceivedPlayerControllerAck", "ServerSetSupressAdminIcon", "ServerShortTimeout", "ServerReadMessageOFTheDay", "ServerGlobalCommand",
    "ServerAcknowledgePossession", "ServerAddAchievementID", "ServerSetSubscribedApp", "ServerRequestDinoOrderGroups", "ServerCheckClientPossession",
];
/// How long after a request its replies still count as replies.
const REPLY_MS: u64 = 1500;

/// The scene a recording is a take of (`tribe-take2` is one of `tribe`). The first six recordings are takes of one: a survivor
/// going about their day in the same place. A fact is held against what the takes of its own scene agree on.
fn scene(session: &str) -> &str {
    session.split_once("-take").map_or("", |(scene, _)| scene)
}

/// What the player did is named by its scene, or by its recording when that is the only take.
fn label(session: &str) -> &str {
    session.split_once("-take").map_or(session, |(scene, _)| scene)
}

/// Enough recordings to call it a fact and not a coincidence.
fn most(stock_has: usize, sessions: usize) -> bool {
    stock_has >= 2 && stock_has * 3 >= sessions * 2
}

type Args = Vec<(String, WireValue)>;
type Names = HashMap<u32, (String, String)>;

/// One side of a session with connection-local numbers replaced by names that survive a reconnect.
#[derive(Default)]
struct View {
    /// Class -> persistent identity -> times it was spawned.
    seen: BTreeMap<String, BTreeMap<String, u32>>,
    /// (class, property) -> identity -> first value.
    state: BTreeMap<(String, String), BTreeMap<String, WireValue>>,
    /// Supply crates told to the player as hurt: each lands on its own timer, wherever it is on the map.
    crates: usize,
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
    for (i, e) in events.iter().enumerate().filter(|(_, e)| e.dir == WireDir::S2C) {
        let Some(g) = e.guid else { continue };
        if e.kind == "spawn" {
            open.insert(g, i);
        }
        if let Some(&at) = open.get(&g) {
            let id: Vec<String> = ["DinoID1", "DinoID2"]
                .iter()
                .filter_map(|k| e.props.iter().find(|(n, _)| n == k))
                .map(|(_, v)| v.display_short())
                .collect();
            if !id.is_empty() {
                dino.entry(at).or_insert_with(|| id.join(":"));
            }
        }
        if e.kind == "rpc"
            && e.name.as_deref() == Some("ClientRestart")
            && let Some((_, WireValue::Guid(p))) = e.args.iter().find(|(n, _)| n == "NewPawn")
        {
            pawn = open.get(p).copied().or(pawn);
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
            let class = e.class.clone().or_else(|| e.actor.clone())?;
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
                // It moves, and nothing says which one it is.
                return None;
            } else {
                let l = location(e)?;
                if class.starts_with("Weap") && near(l) { "mine".into() } else { format!("{:.0},{:.0},{:.0}", l[0], l[1], l[2]) }
            };
            Some((class, id))
        })
        .collect()
}

fn view(events: &[WireEvent]) -> View {
    let ids = identities(events);
    let mut v = View::default();
    let mut now: Names = HashMap::new();
    let mut owned: BTreeSet<u32> = BTreeSet::new();
    for (i, e) in events.iter().enumerate() {
        if e.dir == WireDir::C2S {
            if e.kind == "rpc"
                && let Some(n) = &e.name
            {
                v.requests.push((e.t_ms, n.clone()));
            }
            continue;
        }
        let Some(g) = e.guid else { continue };
        match e.kind.as_str() {
            "spawn" => {
                now.remove(&g);
                owned.remove(&g);
                if let Some((class, id)) = ids[i].clone() {
                    if is_controller(&class) || id == "me" || class.starts_with("Weap") {
                        owned.insert(g);
                    }
                    *v.seen.entry(class.clone()).or_default().entry(id.clone()).or_default() += 1;
                    now.insert(g, (class, id));
                }
            }
            "subobject" if e.name.as_deref() != Some("deleted") => {
                if let (Some(p), Some(n)) = (e.actor_guid, &e.name)
                    && let Some((class, id)) = now.get(&p).cloned()
                {
                    if owned.contains(&p) {
                        owned.insert(g);
                    }
                    now.insert(g, (format!("{class}/{n}"), id));
                }
            }
            "props" => {
                if let Some((class, id)) = now.get(&g).cloned() {
                    for (p, val) in &e.props {
                        let val = named(val, &now);
                        v.state.entry((class.clone(), p.clone())).or_default().entry(id.clone()).or_insert(val);
                    }
                }
            }
            "rpc" => {
                if let (Some(n), Some((class, _))) = (&e.name, now.get(&g).cloned())
                    && (owned.contains(&g) || n.starts_with("Client"))
                    && !MOVES.contains(&n.as_str())
                {
                    let args: Args = e.args.iter().map(|(k, a)| (k.clone(), named(a, &now))).collect();
                    let says = |key: &str, start: &str| args.iter().any(|(k, a)| k == key && matches!(a, WireValue::Str(s) if s.starts_with(start)));
                    if n == "ClientProcessNetExecCommandUnreliable" && says("forActor", "SupplyCrate_") && says("CommandName", "ReplicatedHealth") {
                        // It answers nothing the player did, so it is its own feature.
                        v.crates += 1;
                    } else if n != "ClientRunLocalConsoleCommand" || !says("Command", "arkmods ") {
                        // `arkmods` is OpenARK's own add-on on the recorded server, not ARK.
                        v.calls.push((e.t_ms, class, n.clone(), args));
                    }
                }
            }
            _ => {}
        }
    }
    v
}

fn named(v: &WireValue, now: &Names) -> WireValue {
    match v {
        WireValue::Guid(g) if *g <= 1 => WireValue::Str("none".into()),
        WireValue::Guid(g) => WireValue::Str(now.get(g).map_or_else(|| "asset".into(), |(c, i)| format!("{c}#{i}"))),
        WireValue::Array(a) => WireValue::Array(a.iter().map(|v| named(v, now)).collect()),
        other => other.clone(),
    }
}

fn same(a: &WireValue, b: &WireValue) -> bool {
    a.approx_eq(b, 0.01)
}

/// Up to three examples and how many more.
fn few(mut rows: Vec<String>) -> Option<String> {
    if rows.is_empty() {
        return None;
    }
    rows.sort();
    rows.dedup();
    let more = rows.len().saturating_sub(3);
    rows.truncate(3);
    Some(rows.join("; ") + &if more > 0 { format!("; and {more} more") } else { String::new() })
}

#[derive(Default)]
struct Sheet(BTreeMap<String, Vec<String>>);

impl Sheet {
    fn add(&mut self, name: String, bad: Vec<String>) {
        self.0.entry(name).or_default().extend(bad);
    }
}

type Pair = (View, View);

pub fn score(sessions: &[Session]) -> Vec<Feature> {
    let views: Vec<Pair> = sessions.iter().map(|s| (view(&s.stock), view(&s.ours))).collect();
    let mut sheet = Sheet::default();
    for of in sessions.iter().map(|s| scene(&s.name)).collect::<BTreeSet<_>>() {
        let takes: Vec<(&Session, &Pair)> = sessions.iter().zip(&views).filter(|(s, _)| scene(&s.name) == of).collect();
        shown(&takes, &mut sheet);
        stated(&takes, &mut sheet);
        joined(&takes, &mut sheet);
    }
    answered(sessions, &views, &mut sheet);
    walked(sessions, &views, &mut sheet);
    sheet.0.into_iter().map(|(name, bad)| Feature { name, why: few(bad) }).collect()
}

/// Everything the world shows: the same things, as many times.
fn shown(takes: &[(&Session, &Pair)], sheet: &mut Sheet) {
    let classes: BTreeSet<&String> = takes.iter().flat_map(|(_, (s, _))| s.seen.keys()).collect();
    for class in classes {
        let ids: BTreeSet<&String> = takes.iter().filter_map(|(_, (s, _))| s.seen.get(class)).flat_map(|m| m.keys()).collect();
        for id in ids {
            let n = |v: &View| v.seen.get(class).and_then(|m| m.get(id)).copied().unwrap_or(0);
            let stock: Vec<u32> = takes.iter().map(|(_, (s, _))| n(s)).filter(|c| *c > 0).collect();
            // A creature can walk out of sight and back, so only a thing that stays put is counted.
            let creature = class.contains("Character_BP");
            if !most(stock.len(), takes.len()) || (!creature && stock.iter().any(|c| *c != stock[0])) {
                continue;
            }
            let bad = takes
                .iter()
                .filter(|(_, (s, o))| n(s) > 0 && if creature { n(o) == 0 } else { n(o) != n(s) })
                .map(|(run, (s, o))| format!("{id} shown {} time(s), stock {} ({})", n(o), n(s), run.name))
                .collect();
            sheet.add(format!("shows {class}"), bad);
        }
    }
}

/// What those things say about themselves. The survivor's own state counts property by property.
fn stated(takes: &[(&Session, &Pair)], sheet: &mut Sheet) {
    let keys: BTreeSet<&(String, String)> = takes.iter().flat_map(|(_, (s, _))| s.state.keys()).collect();
    for key in keys {
        let (class, prop) = key;
        let get = |v: &View, id: &String| v.state.get(key).and_then(|m| m.get(id)).cloned();
        let ids: BTreeSet<&String> = takes.iter().filter_map(|(_, (s, _))| s.state.get(key)).flat_map(|m| m.keys()).collect();
        for id in ids {
            let stock: Vec<WireValue> = takes.iter().filter_map(|(_, (s, _))| get(s, id)).collect();
            if !most(stock.len(), takes.len()) || stock.iter().any(|v| !same(v, &stock[0])) {
                continue;
            }
            let mut bad = Vec::new();
            for (run, (s, o)) in takes {
                let Some(want) = get(s, id) else { continue };
                match get(o, id) {
                    None => bad.push(format!("{prop} of {id} never sent ({})", run.name)),
                    Some(v) if !same(&v, &want) => {
                        bad.push(format!("{prop} of {id} is {}, stock {} ({})", v.display_short(), want.display_short(), run.name));
                    }
                    _ => {}
                }
            }
            let single = id == "me" || id == "the" || id == "mine";
            sheet.add(if single { format!("state {class}.{}", property(prop)) } else { format!("state {class}") }, bad);
        }
    }
}

type Reply<'a> = (&'a String, &'a Args);

/// Something the player did, not joining or walking.
fn is_action(request: &str) -> bool {
    !MOVES.contains(&request) && !JOINING.contains(&request)
}

/// Joining, one feature per call the server makes: every call stock makes on most joins, as often, and none it never makes.
fn joined(takes: &[(&Session, &Pair)], sheet: &mut Sheet) {
    let until = |v: &View| v.requests.iter().find(|(_, n)| is_action(n)).map_or(u64::MAX, |r| r.0);
    let part = |v: &View| -> BTreeMap<(String, String), usize> {
        let (end, mut m) = (until(v), BTreeMap::new());
        for (_, class, n, args) in v.calls.iter().filter(|c| c.0 < end) {
            let args: Vec<String> = args.iter().filter(|(_, v)| !matches!(v, WireValue::Float(_))).map(|(k, v)| format!("{k}={}", v.display_short())).collect();
            *m.entry((format!("{}.{n}", class.split('/').next().unwrap_or(class)), args.join(" "))).or_default() += 1;
        }
        m
    };
    let parts: Vec<_> = takes.iter().map(|(_, (s, o))| (part(s), part(o))).collect();
    let known: BTreeSet<&(String, String)> = parts.iter().flat_map(|(s, _)| s.keys()).collect();
    for call in &known {
        let stock: Vec<usize> = parts.iter().filter_map(|(s, _)| s.get(*call)).copied().collect();
        if !most(stock.len(), parts.len()) || stock.iter().any(|c| *c != stock[0]) {
            continue;
        }
        let mut bad = Vec::new();
        for ((s, o), (run, _)) in parts.iter().zip(takes) {
            let n = o.get(*call).copied().unwrap_or(0);
            if s.contains_key(*call) && n != stock[0] {
                bad.push(format!("({}) made {n} time(s), stock {} ({})", call.1.chars().take(90).collect::<String>(), stock[0], run.name));
            }
        }
        sheet.add(format!("joining {}", call.0), bad);
    }
}

/// The calls that answer the `nth` time the player made `request`; None when it was never made.
fn replies<'a>(v: &'a View, request: &str, nth: usize) -> Option<Vec<Reply<'a>>> {
    let acts: Vec<&(u64, String)> = v.requests.iter().filter(|(_, n)| is_action(n)).collect();
    let at = acts.iter().enumerate().filter(|(_, (_, n))| n == request).nth(nth)?.0;
    let from = acts[at].0;
    // Requests of the same moment share their replies.
    let until = acts[at..].iter().map(|a| a.0).find(|t| *t > from + 40).unwrap_or(u64::MAX).min(from + REPLY_MS);
    Some(v.calls.iter().filter(|(t, ..)| *t >= from && *t < until).map(|(_, _, n, a)| (n, a)).collect())
}

/// What each request is answered with: the same calls with the same arguments, nothing missing and nothing extra.
fn answered(sessions: &[Session], views: &[Pair], sheet: &mut Sheet) {
    let mut asked: Vec<(usize, String, usize)> = Vec::new();
    for (i, (s, _)) in views.iter().enumerate() {
        let mut count: HashMap<&String, usize> = HashMap::new();
        for (_, n) in s.requests.iter().filter(|(_, n)| is_action(n)) {
            let c = count.entry(n).or_default();
            asked.push((i, n.clone(), *c));
            *c += 1;
        }
    }
    // An argument stock itself fills differently from one recording to the next is not compared.
    let mut varies: BTreeSet<(String, String)> = BTreeSet::new();
    let mut example: HashMap<(String, String, usize), Args> = HashMap::new();
    for (i, name, nth) in &asked {
        let mut turn: HashMap<&String, usize> = HashMap::new();
        for (call, args) in replies(&views[*i].0, name, *nth).unwrap_or_default() {
            let k = turn.entry(call).or_default();
            let first = example.entry((name.clone(), call.clone(), *k)).or_insert_with(|| args.clone());
            *k += 1;
            for (a, v) in args {
                if first.iter().find(|(n, _)| n == a).is_none_or(|(_, f)| !same(f, v)) {
                    varies.insert((call.clone(), a.clone()));
                }
            }
        }
    }
    let fixed = |call: &str, args: &Args| -> Args {
        let keep = |a: &String, v: &WireValue| !matches!(v, WireValue::Float(_)) && !varies.contains(&(call.to_string(), a.clone()));
        args.iter().filter(|(a, v)| keep(a, v)).cloned().collect()
    };
    let equal = |a: &Args, b: &Args| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.0 == y.0 && same(&x.1, &y.1));
    for (i, name, nth) in &asked {
        let want = replies(&views[*i].0, name, *nth).unwrap_or_default();
        let feature = format!("answers {name} ({})", label(&sessions[*i].name));
        let Some(got) = replies(&views[*i].1, name, *nth) else {
            sheet.add(feature, vec!["the request could not be made: what it acts on was never sent".into()]);
            continue;
        };
        let mut left: Vec<(&String, Args)> = got.iter().map(|(n, a)| (*n, fixed(n, a))).collect();
        let mut bad = Vec::new();
        for (call, args) in &want {
            let args = fixed(call, args);
            match left.iter().position(|(n, a)| n == call && equal(a, &args)) {
                Some(h) => {
                    left.remove(h);
                }
                None => bad.push(format!("no matching {call}")),
            }
        }
        bad.extend(left.iter().map(|(n, _)| format!("extra {n}")));
        sheet.add(feature, bad);
    }
}

/// Walking, whether every request had its target, and what was said out of turn.
fn walked(sessions: &[Session], views: &[Pair], sheet: &mut Sheet) {
    let count = |events: &[WireEvent], n: &str| events.iter().filter(|e| e.kind == "rpc" && e.name.as_deref() == Some(n)).count();
    for s in sessions {
        let (a, b) = (count(&s.stock, "ClientAdjustPosition"), count(&s.ours, "ClientAdjustPosition"));
        let mut bad = Vec::new();
        if a != b {
            bad.push(format!("the server moved the player back {b} time(s), stock {a}"));
        }
        if count(&s.stock, "ClientAckGoodMove") > 0 && count(&s.ours, "ClientAckGoodMove") == 0 {
            bad.push("no move was accepted".into());
        }
        sheet.add(format!("walks ({})", label(&s.name)), bad);
        sheet.add(format!("every request reaches its target ({})", label(&s.name)), s.unsent.iter().cloned().collect());
    }
    let calls = |stock: bool| -> BTreeSet<String> {
        views.iter().flat_map(|(s, o)| if stock { &s.calls } else { &o.calls }).map(|c| c.2.clone()).collect()
    };
    let bad = views.iter().zip(sessions).filter(|((s, o), _)| s.crates > 0 && o.crates == 0);
    let bad = bad.map(|((s, _), run)| format!("never told, stock {} time(s) ({})", s.crates, run.name)).collect();
    if views.iter().filter(|(s, _)| s.crates > 0).count() >= 2 {
        sheet.add("supply crates tell their health".into(), bad);
    }
    sheet.add("makes no call stock never makes".into(), calls(false).difference(&calls(true)).cloned().collect());
}
