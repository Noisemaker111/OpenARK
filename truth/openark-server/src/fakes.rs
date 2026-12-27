//! Fake servers made from stock's own packets. Each is wrong in one way a player would notice, and the score has to notice too:
//! a pack is not signed while one of them gets away with it. One is right, and has to win everything.
use crate::features::{ARRIVING_MS, Session, score};

use ark_server_net::wire_proxy::{WireDir, WireEvent, WireValue};

type Fake = fn(&[WireEvent]) -> Vec<WireEvent>;

fn from_server(e: &WireEvent) -> bool {
    e.dir == WireDir::S2C
}

fn is_call(e: &WireEvent) -> bool {
    from_server(e) && e.kind == "rpc"
}

fn is(e: &WireEvent, name: &str) -> bool {
    e.name.as_deref() == Some(name)
}

/// Where the join is over.
fn playing(events: &[WireEvent]) -> usize {
    events.iter().position(|e| e.dir == WireDir::C2S && is(e, "ServerRequestActorItems")).unwrap_or(events.len() / 2)
}

fn silent(events: &[WireEvent]) -> Vec<WireEvent> {
    events.iter().filter(|e| !from_server(e)).cloned().collect()
}

/// Lets the player in and accepts every move, and says nothing else.
fn accepts_only(events: &[WireEvent]) -> Vec<WireEvent> {
    let pawn = events.iter().find(|e| is_call(e) && is(e, "ClientAckGoodMove")).and_then(|e| e.actor_guid.or(e.guid));
    let body = |e: &WireEvent| matches!(e.kind.as_str(), "spawn" | "subobject") && (e.guid == pawn || e.actor_guid == pawn);
    events.iter().filter(|e| !from_server(e) || e.kind == "control" || is(e, "ClientAckGoodMove") || body(e)).cloned().collect()
}

/// Stock, with 500 copies of something it shows put somewhere else.
fn crowd(events: &[WireEvent], like: fn(&str) -> bool) -> Vec<WireEvent> {
    let model = events.iter().rfind(|e| from_server(e) && e.kind == "spawn" && e.class.as_deref().is_some_and(like) && e.detail.is_some());
    let Some(model) = model else { return Vec::new() };
    let mut all = events.to_vec();
    for n in 0..500_u32 {
        let mut e = model.clone();
        e.guid = Some(4_000_000 + n);
        e.detail = Some(format!("loc=[{},2000,0]", 1000 + n * 7));
        e.props.clear();
        all.push(e);
    }
    all
}

fn creatures(events: &[WireEvent]) -> Vec<WireEvent> {
    crowd(events, |c| c.contains("Character_BP"))
}

fn structures(events: &[WireEvent]) -> Vec<WireEvent> {
    crowd(events, |c| !["Character_BP", "Controller", "State", "Weap", "Pawn"].iter().any(|s| c.contains(s)))
}

fn noise(events: &[WireEvent]) -> Vec<WireEvent> {
    let mut all = events.to_vec();
    let t = all.last().map_or(0, |e| e.t_ms);
    all.extend((0..500).map(|_| WireEvent::new(t, WireDir::S2C, "raw_undecoded")));
    all
}

/// Every decimal the server says in a call after the join.
fn decimals(events: &[WireEvent]) -> Vec<WireEvent> {
    let from = playing(events);
    let mut all = events.to_vec();
    for e in all.iter_mut().skip(from).filter(|e| is_call(e) && !is(e, "ClientAckGoodMove") && !crate::features::PUTS_RIGHT.iter().any(|n| is(e, n))) {
        for (_, v) in &mut e.args {
            if let WireValue::Float(f) = v {
                *f = 9999.0;
            }
        }
    }
    all
}

const HEALTH: &str = "ReplicatedCurrentHealth";

/// The survivor's health falls to nothing at the end, while stock's lives.
fn dies(events: &[WireEvent]) -> Vec<WireEvent> {
    let theirs = |e: &&WireEvent| from_server(e) && e.kind == "props" && e.actor.as_deref().is_some_and(|a| a.contains("PlayerPawn")) && e.props.iter().any(|(n, _)| n == HEALTH);
    let Some(mut e) = events.iter().rfind(theirs).cloned() else { return Vec::new() };
    e.props = vec![(HEALTH.into(), WireValue::Float(0.0))];
    let mut all = events.to_vec();
    all.push(e);
    all
}

/// Points at one wrong file wherever it points at any.
fn wrong_files(events: &[WireEvent]) -> Vec<WireEvent> {
    let mut all = events.to_vec();
    for e in all.iter_mut().filter(|e| e.kind == "path") {
        e.name = Some("/Game/Wrong.Wrong_C".into());
    }
    all
}

/// Has the player stand still, a few steps from where they first moved.
fn stands_still(events: &[WireEvent]) -> Vec<WireEvent> {
    let first = events.iter().find(|e| e.dir == WireDir::C2S && is(e, "ServerMove"));
    let Some((_, WireValue::Array(at))) = first.and_then(|e| e.args.iter().find(|(n, _)| n == "ClientLoc")) else { return Vec::new() };
    // A few steps aside, for the recordings where nobody walks.
    let at = WireValue::Array(at.iter().map(|v| if let WireValue::Float(f) = v { WireValue::Float(f + 500.0) } else { v.clone() }).collect());
    let mut all = events.to_vec();
    for e in all.iter_mut().filter(|e| is_call(e) && is(e, "ClientAckGoodMove")) {
        e.name = Some("ClientAdjustPosition".into());
        e.args.push(("NewLoc".into(), at.clone()));
    }
    all
}

/// Has the player a hand's width from where they are, at every move.
fn aside(events: &[WireEvent]) -> Vec<WireEvent> {
    let time = |e: &WireEvent| e.args.iter().find(|(n, _)| n == "TimeStamp").and_then(|(_, v)| if let WireValue::Float(t) = v { Some(t.to_bits()) } else { None });
    let said: std::collections::HashMap<u64, Vec<WireValue>> = events.iter().filter(|e| e.dir == WireDir::C2S && e.name.as_deref().is_some_and(|n| n.starts_with("ServerMove")))
        .filter_map(|e| match &e.args.iter().find(|(n, _)| n == "ClientLoc")?.1 { WireValue::Array(at) => Some((time(e)?, at.clone())), _ => None }).collect();
    let mut all = events.to_vec();
    for e in all.iter_mut().filter(|e| is_call(e) && is(e, "ClientAckGoodMove")) {
        let Some(mut at) = time(e).and_then(|t| said.get(&t).cloned()) else { continue };
        if let Some(WireValue::Float(x)) = at.first_mut() { *x += 10.0 }
        e.name = Some("ClientAdjustPosition".into());
        e.args.push(("NewLoc".into(), WireValue::Array(at)));
    }
    all
}

/// Nobody can tell its creatures apart.
fn nameless(events: &[WireEvent]) -> Vec<WireEvent> {
    let mut all = events.to_vec();
    for e in &mut all {
        e.props.retain(|(n, _)| n != "DinoID1" && n != "DinoID2");
    }
    all
}

/// Its creatures stand where they stood: nothing that was not in view at first ever comes into it.
fn rooted(events: &[WireEvent]) -> Vec<WireEvent> {
    let creature = |e: &WireEvent| from_server(e) && e.kind == "spawn" && e.class.as_deref().or(e.actor.as_deref()).is_some_and(|c| c.contains("Character_BP"));
    let began = events.iter().find(|e| creature(e)).map_or(0, |e| e.t_ms);
    let mut never = std::collections::HashSet::new();
    let mut all = Vec::new();
    for e in events {
        if from_server(e) && e.kind == "spawn" && let Some(g) = e.guid {
            // Numbers are reused.
            if creature(e) && e.t_ms > began + ARRIVING_MS { never.insert(g); } else { never.remove(&g); }
        }
        let its = |g: Option<u32>| g.is_some_and(|g| never.contains(&g));
        if !from_server(e) || !(its(e.guid) || its(e.actor_guid)) {
            all.push(e.clone());
        }
    }
    all
}

/// Stock, on this machine instead of across the internet: right in everything, and sooner.
fn sooner(events: &[WireEvent]) -> Vec<WireEvent> {
    let mut all = events.to_vec();
    for (n, e) in all.iter_mut().filter(|e| from_server(e)).enumerate() {
        // Not by the same every time.
        e.t_ms = e.t_ms.saturating_sub(20 + n as u64 * 7 % 25);
    }
    all
}

/// Has more supply crates fall than stock ever has, each somewhere of its own.
fn crates(events: &[WireEvent]) -> Vec<WireEvent> {
    let crate_ = |e: &&WireEvent| from_server(e) && e.kind == "spawn" && e.class.as_deref().or(e.actor.as_deref()).is_some_and(|c| c.starts_with("SupplyCrate_"));
    let Some(one) = events.iter().find(crate_) else { return Vec::new() };
    let mut all = events.to_vec();
    let t = all.last().map_or(0, |e| e.t_ms);
    all.extend((0..30).map(|k| {
        let mut e = one.clone();
        (e.t_ms, e.guid, e.detail) = (t, Some(3_000_000 + k), Some(format!("loc=[{}.0,0.0,0.0]", k * 1000)));
        e
    }));
    all
}

/// Gives the player nothing new, whatever they strike or make.
fn gives_nothing(events: &[WireEvent]) -> Vec<WireEvent> {
    events.iter().filter(|e| !(from_server(e) && is(e, "ClientAddActorItem"))).cloned().collect()
}

/// Its creatures never stand still: each says it is somewhere new four times where stock says so once.
fn fidgets(events: &[WireEvent]) -> Vec<WireEvent> {
    let mut all = Vec::new();
    for e in events {
        all.push(e.clone());
        if !from_server(e) || e.kind != "props" { continue }
        let Some((_, WireValue::Str(at))) = e.props.iter().find(|(n, _)| n == "ReplicatedMovement") else { continue };
        for step in 1..4 {
            let mut more = e.clone();
            more.props = vec![("ReplicatedMovement".into(), WireValue::Str(format!("{at} and {step} on, {}", all.len())))];
            all.push(more);
        }
    }
    all
}

/// Bites a creature as soon as it is shown, in every recording.
fn bites(events: &[WireEvent], class: &str) -> Vec<WireEvent> {
    let mut all = Vec::new();
    for e in events {
        all.push(e.clone());
        if !from_server(e) || e.kind == "rpc" || !e.actor.as_deref().or(e.class.as_deref()).is_some_and(|c| c.contains(class)) || !e.props.iter().any(|(n, _)| n == "DinoID1") { continue }
        let Some((_, WireValue::Float(had))) = e.props.iter().find(|(n, _)| n == HEALTH) else { continue };
        let mut hurt = e.clone();
        hurt.kind = "props".into();
        hurt.props = vec![(HEALTH.into(), WireValue::Float(had - 20.0))];
        all.push(hurt);
    }
    all
}

fn bites_one(events: &[WireEvent]) -> Vec<WireEvent> {
    bites(events, "Chalico_Character_BP")
}

fn bites_all(events: &[WireEvent]) -> Vec<WireEvent> {
    bites(events, "Character_BP")
}

/// Shares what a creature has earned before the first wait is over, and so less of it.
fn shares_early(events: &[WireEvent]) -> Vec<WireEvent> {
    let mut had = std::collections::HashSet::new();
    let mut all = events.to_vec();
    for e in all.iter_mut().filter(|e| from_server(e)) {
        if e.kind == "spawn" && let Some(g) = e.guid { had.remove(&g); }
        let Some(g) = e.guid else { continue };
        for (_, v) in e.props.iter_mut().filter(|(n, _)| n == "ReplicatedExperiencePoints") {
            if had.insert(g) { continue }
            if let WireValue::Float(xp) = v { *xp -= 0.4 }
        }
    }
    all
}

/// Whether it must win nothing of a kind, lose some of it, or win it all.
enum Must {
    WinNone(&'static str),
    LoseSome(&'static str),
    WinAll(&'static str),
}
use Must::{LoseSome, WinAll, WinNone};

const FAKES: [(&str, Fake, &[Must]); 19] = [
    ("is stock itself but answers sooner", sooner, &[WinAll("")]),
    ("says nothing", silent, &[WinNone("")]),
    (
        "lets the player in and answers nothing",
        accepts_only,
        &[WinNone("makes no"), WinNone("shows no"), WinNone("sends nothing"), WinNone("every request"), WinNone("answers ")],
    ),
    ("adds 500 creatures", creatures, &[WinNone("shows no creature")]),
    ("lets no creature walk into view", rooted, &[LoseSome("shows "), LoseSome("state ")]),
    ("adds 500 structures", structures, &[WinNone("shows no other thing")]),
    ("drops 30 more supply crates", crates, &[WinNone("shows no other thing")]),
    ("gives nothing for a blow", gives_nothing, &[WinNone("answers ServerStopAltFire (crafting)")]),
    ("has creatures that never stand still", fidgets, &[LoseSome("state Moschops_Character_BP_C")]),
    ("always bites the same creature", bites_one, &[LoseSome("state Chalico_Character_BP_C")]),
    ("bites every creature", bites_all, &[LoseSome("state Chalico_Character_BP_C"), LoseSome("state Carno_Character_BP_C"), LoseSome("state Argent_Character_BP_C")]),
    ("shares a creature's experience early", shares_early, &[WinNone("state Rex_Character_BP_C/DinoCharacterStatus_BP_Rex_C1")]),
    ("adds 500 unreadable packets", noise, &[WinNone("sends nothing unreadable")]),
    ("says 9999 for every decimal", decimals, &[LoseSome("answers ")]),
    ("kills the survivor", dies, &[LoseSome("state PlayerPawn")]),
    ("points at the wrong files", wrong_files, &[LoseSome("state "), LoseSome("answers ")]),
    ("has the player stand still", stands_still, &[WinNone("walks ")]),
    ("has the player ten centimetres aside", aside, &[WinNone("walks ")]),
    ("does not say which creature is which", nameless, &[WinNone("shows no creature")]),
];

/// What a fake server got away with.
pub fn pass(sessions: &mut [Session]) -> Vec<String> {
    let mut wrong = Vec::new();
    for (what, fake, musts) in FAKES {
        std::thread::scope(|t| {
            for s in sessions.iter_mut() {
                t.spawn(|| s.ours = fake(&s.stock));
            }
        });
        if sessions.iter().any(|s| s.ours.is_empty()) {
            wrong.push(format!("a server that {what} could not be made from these recordings"));
            continue;
        }
        let result = score(sessions);
        println!("a server that {what}: {} of {}", result.iter().filter(|f| f.why.is_none()).count(), result.len());
        for must in musts {
            let (WinNone(kind) | LoseSome(kind) | WinAll(kind)) = must;
            let of: Vec<_> = result.iter().filter(|f| f.name.starts_with(kind)).collect();
            let won: Vec<&str> = of.iter().filter(|f| f.why.is_none()).map(|f| f.name.as_str()).collect();
            if matches!(must, WinAll(_)) {
                wrong.extend(of.iter().filter_map(|f| Some(format!("a server that {what} loses {}: {}", f.name, f.why.as_ref()?))));
                continue;
            }
            let fine = if matches!(must, WinNone(_)) { won.is_empty() } else { won.len() < of.len() };
            if of.is_empty() || !fine {
                wrong.push(format!("a server that {what} still wins {} of {}: {}", won.len(), of.len(), won.iter().take(6).copied().collect::<Vec<_>>().join(", ")));
            }
        }
    }
    wrong
}
