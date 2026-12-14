//! Wild dino removal witness: every wild dino `Die`, `FellOutOfWorld`, `SetLifeSpan` and
//! `UWorld::DestroyActor` (arkfix taps) becomes one `witness.jsonl` row with ids, class, level, age,
//! stasis clocks, last damage, the stock despawn intervals, the nearest player, a cause and the caller
//! chain named from the server symbol map (and the Blueprint calls, when a script did it). Removals a player could notice (a living dino destroyed,
//! anything within 300 m of a player, a fall out of the world) also print one `livemods: witness:`
//! journal line, so the next vanished dino names what removed it. `witness-summary.json` counts
//! removals by cause and caller, and wild dinos' failed floor depenetrations (the stuck-in-floor
//! rule's precursor, far more frequent than its destroys), so A/B runs compare both.
use crate::players;
use ark_contracts::kv::{json_escape, now_unix_ms};
use ark_server_abi::abi::{Regs, TAP_DESTROY, TAP_DIE, TAP_FELL_OUT, TAP_LIFESPAN, TAP_PENETRATION};
use ark_server_abi::offsets::WILD_TEAM_MAX;
use ark_server_abi::removal::{
    BAD_FLOOR_PENETRATION_LIMIT, PenetrationHit, bad_floor_penetrations, damage_type_name, penetration_hit, script_callers,
    stasis_clocks, tap_callers,
};
use ark_server_abi::sim::is_stasised;
use ark_server_abi::ue::is_pending_kill;
use ark_server_abi::world::{actor_location_arr, game_world, world_time_seconds};
use ark_server_abi::{reflect, symbols};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const WITNESS_JSONL: &str = "witness.jsonl";
pub const WITNESS_SUMMARY: &str = "witness-summary.json";
/// A removal this close to a player (cm) is one they could see.
const NEAR_CM: f32 = 30_000.0;
const JOURNAL_PER_MINUTE: u32 = 40;
const ROTATE_BYTES: u64 = 16 << 20;
const MAX_NOTES: usize = 8192;
const CHAIN_DEPTH: usize = 12;
const SCRIPT_DEPTH: usize = 4;
const MAX_BAD_FLOOR_ROWS: u32 = 4000;
const MAX_BAD_FLOOR_KEYS: usize = 256;

/// What the witness saw happen to one dino before its removal.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notes {
    pub died: Option<String>,
    pub fell_out: bool,
    pub lifespan_s: Option<f32>,
}

/// The dino's state at the moment of the event, as stock despawn rules see it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub dead: bool,
    pub age_s: Option<f64>,
    pub stasised_for_s: Option<f64>,
    pub auto_destroy_s: f32,
    pub stasised_destroy_s: f32,
    pub outside_volume_destroy_s: f32,
    /// `AActor::InitialLifeSpan`: a positive span arms the `LifeSpanExpired` timer at spawn.
    pub initial_lifespan_s: f32,
}

/// Frames that only forward a removal (`AActor::Destroy` -> `UWorld::DestroyActor`).
fn is_forwarder(frame: &str) -> bool {
    ["AActor::Destroy+", "AActor::K2_DestroyActor", "AActor::execK2_DestroyActor", "UWorld::DestroyActor+"]
        .iter()
        .any(|p| frame.starts_with(p))
}

/// The first caller that decided the removal (past forwarders), or `?`.
pub fn decider(chain: &[String]) -> &str {
    chain.iter().find(|f| !is_forwarder(f)).map_or("?", String::as_str)
}

/// The caller a summary counts a removal under: the innermost Blueprint call, else the native decider.
pub fn caller_key(chain: &[String], script: &[String]) -> String {
    match script.first() {
        Some(s) => format!("script {}", s.split(" > ").next().unwrap_or(s)),
        None => decider(chain).split('+').next().unwrap_or("?").to_string(),
    }
}

/// One cause per removal: the stock despawn rule whose function is on the stack, else what the
/// witness saw earlier (a death, a fall, a lifespan), else the Blueprint call or native caller that
/// destroyed it.
pub fn cause(chain: &[String], script: &[String], f: &Facts, n: &Notes) -> String {
    let on_stack = |name: &str| chain.iter().any(|c| c.starts_with(name));
    let age = f.age_s.unwrap_or(-1.0);
    let parked = f.stasised_for_s.unwrap_or(-1.0);
    if on_stack("APrimalDinoCharacter::Stasis+") {
        return format!("stasis-age: entered stasis {age:.0} s old (StasisAutoDestroyInterval {:.0} s)", f.auto_destroy_s);
    }
    if on_stack("APrimalDinoCharacter::HandleUnstasised+") {
        let rule = if f.auto_destroy_s > 0.0 && age > f.auto_destroy_s as f64 {
            format!("unstasis-age: {age:.0} s old (StasisAutoDestroyInterval {:.0} s)", f.auto_destroy_s)
        } else if f.stasised_destroy_s > 0.0 && parked > f.stasised_destroy_s as f64 {
            format!("unstasis-parked: stasised {parked:.0} s (StasisedDestroyInterval {:.0} s)", f.stasised_destroy_s)
        } else if f.outside_volume_destroy_s > 0.0 && parked > f.outside_volume_destroy_s as f64 {
            format!(
                "unstasis-outside-spawn-volume: stasised {parked:.0} s outside its spawner (interval {:.0} s)",
                f.outside_volume_destroy_s
            )
        } else {
            "unstasis-overpopulation: more than 1600 wild NPCs awake".to_string()
        };
        return rule;
    }
    if on_stack("UShooterCharacterMovement::ResolvePenetrationImpl+") {
        return "stuck-in-floor: more than 10 failed floor depenetrations (BadFloorPenetrationCount)".to_string();
    }
    if let Some(d) = &n.died {
        return format!("corpse: {d}");
    }
    if f.dead {
        return "corpse: died before the witness saw it".to_string();
    }
    if n.fell_out {
        return "fell-out-of-world".to_string();
    }
    if let Some(s) = n.lifespan_s {
        return format!("lifespan: {s:.0} s set while alive");
    }
    if f.initial_lifespan_s > 0.0 && decider(chain).starts_with("FTimerManager::Tick+") {
        return format!("lifespan: InitialLifeSpan {:.0} s ran out", f.initial_lifespan_s);
    }
    match script.first() {
        Some(s) => format!("destroyed-by: script {s}"),
        None => format!("destroyed-by: {}", decider(chain)),
    }
}

/// The summary key for a cause: its label before the first `:`.
pub fn cause_kind(cause: &str) -> &str {
    cause.split(':').next().unwrap_or(cause)
}

/// Wild dinos entering `ResolvePenetrationImpl`, by their `BadFloorPenetrationCount` at entry.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Penetrations {
    pub calls: u64,
    /// Entries with a count of at least half the limit.
    pub half_limit: u64,
    /// Entries past the limit: stock destroys the dino unless it is stuck in a character or structure.
    pub past_limit: u64,
    pub max: i32,
}

impl Penetrations {
    pub fn add(&mut self, count: i32) {
        self.calls += 1;
        self.half_limit += u64::from(count >= BAD_FLOOR_PENETRATION_LIMIT / 2);
        self.past_limit += u64::from(count > BAD_FLOOR_PENETRATION_LIMIT);
        self.max = self.max.max(count);
    }

    pub fn json(&self) -> String {
        format!(
            "{{\"wild_calls\":{},\"half_limit\":{},\"past_limit\":{},\"max\":{}}}",
            self.calls, self.half_limit, self.past_limit, self.max
        )
    }
}

/// What a wild dino's floor sweep started inside: the component class and its mesh, else the actor class.
pub fn bad_floor_key(component_class: &str, mesh: &str, actor_class: &str) -> String {
    match (component_class, mesh) {
        ("", _) => format!("actor {}", if actor_class.is_empty() { "none" } else { actor_class }),
        (c, "") => c.to_string(),
        (c, m) => format!("{c} {m}"),
    }
}

/// At most `JOURNAL_PER_MINUTE` journal lines per minute; the rest are counted.
#[derive(Default)]
pub struct Limiter {
    minute: u64,
    sent: u32,
    pub dropped: u32,
}

impl Limiter {
    pub fn allow(&mut self, now_ms: u64) -> bool {
        let m = now_ms / 60_000;
        if m != self.minute {
            self.minute = m;
            self.sent = 0;
        }
        self.sent += 1;
        let ok = self.sent <= JOURNAL_PER_MINUTE;
        if !ok {
            self.dropped += 1;
        }
        ok
    }
}

struct State {
    dir: Option<PathBuf>,
    buf: String,
    notes: HashMap<usize, Notes>,
    players: Vec<(String, [f32; 3])>,
    by_cause: BTreeMap<String, u64>,
    by_caller: BTreeMap<String, u64>,
    penetrations: Penetrations,
    bad_floor: BTreeMap<String, u64>,
    /// Every wild dino entry, by what the hit that sent it there is in (A/B runs: which geometry
    /// makes dinos start inside it more often than stock).
    penetration_by: BTreeMap<String, u64>,
    bad_floor_rows: u32,
    since_ms: u64,
    summary_dirty: bool,
    last_summary_ms: u64,
    limit: Limiter,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| {
        let mut s = s.try_borrow_mut().ok()?;
        let st = s.get_or_insert_with(|| State {
            dir: None,
            buf: String::new(),
            notes: HashMap::new(),
            players: vec![],
            by_cause: BTreeMap::new(),
            by_caller: BTreeMap::new(),
            penetrations: Penetrations::default(),
            bad_floor: BTreeMap::new(),
            penetration_by: BTreeMap::new(),
            bad_floor_rows: 0,
            since_ms: now_unix_ms(),
            summary_dirty: false,
            last_summary_ms: 0,
            limit: Limiter::default(),
        });
        Some(f(st))
    })
}

/// Every livemods pass: learns the map dir and player positions, writes buffered rows.
pub fn tick(dir: &Path, gm: usize) {
    symbols::preload();
    let players: Vec<(String, [f32; 3])> = players::connected(gm)
        .into_iter()
        .filter_map(|p| {
            let pawn = reflect::get::<usize>(p.pc, "Pawn").filter(|&a| a != 0)?;
            Some((players::name(p), actor_location_arr(pawn)?))
        })
        .collect();
    with(|st| {
        st.dir.get_or_insert_with(|| dir.to_path_buf());
        st.players = players;
        flush(st, dir);
    });
}

fn flush(st: &mut State, dir: &Path) {
    if !st.buf.is_empty() {
        let path = dir.join(WITNESS_JSONL);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > ROTATE_BYTES) {
            let _ = std::fs::rename(&path, dir.join(format!("{WITNESS_JSONL}.1")));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = f.write_all(st.buf.as_bytes());
        }
        st.buf.clear();
    }
    let now = now_unix_ms();
    if st.summary_dirty && now.saturating_sub(st.last_summary_ms) >= 10_000 {
        st.summary_dirty = false;
        st.last_summary_ms = now;
        let map = |m: &BTreeMap<String, u64>| {
            m.iter().map(|(k, v)| format!("\"{}\":{v}", json_escape(k))).collect::<Vec<_>>().join(",")
        };
        let body = format!(
            "{{\"since_ms\":{},\"at_ms\":{now},\"journal_dropped\":{},\"by_cause\":{{{}}},\"by_caller\":{{{}}},\"penetration\":{},\"bad_floor\":{{{}}},\"penetration_by\":{{{}}}}}\n",
            st.since_ms,
            st.limit.dropped,
            map(&st.by_cause),
            map(&st.by_caller),
            st.penetrations.json(),
            map(&st.bad_floor),
            map(&st.penetration_by)
        );
        ark_contracts::kv::atomic_write_logged("livemods", &dir.join(WITNESS_SUMMARY), &body);
    }
}

/// Wild dinos the stuck-in-floor rule destroyed since the server started (the parity probe's rows).
pub fn stuck_in_floor_removals() -> u64 {
    with(|st| st.by_cause.iter().filter(|(c, _)| c.as_str() == "stuck-in-floor").map(|(_, n)| *n).sum()).unwrap_or(0)
}

fn is_wild_dino(a: usize) -> bool {
    a != 0
        && reflect::is_a(a, "PrimalDinoCharacter")
        && reflect::get::<i32>(a, "TargetingTeam").is_some_and(|t| t < WILD_TEAM_MAX)
}

/// Called from `livemods_tap_v1` for every tap; cheap unless the actor is a wild dino.
pub fn on_tap(kind: u32, r: &Regs) {
    match kind {
        TAP_DIE if is_wild_dino(r.rdi) => died(r),
        TAP_FELL_OUT if is_wild_dino(r.rdi) => event(r, r.rdi, "fell_out"),
        TAP_LIFESPAN if is_wild_dino(r.rdi) => lifespan(r),
        TAP_DESTROY if is_wild_dino(r.rsi) && !unsafe { is_pending_kill(r.rsi) } => event(r, r.rsi, "destroy"),
        TAP_PENETRATION => {
            if let Some((owner, count)) = bad_floor_penetrations(r.rdi)
                && is_wild_dino(owner)
            {
                with(|st| {
                    st.penetrations.add(count);
                    st.summary_dirty = true;
                });
                if let Some(h) = penetration_hit(r.rdx) {
                    let key = hit_key(&h);
                    with(|st| bump(&mut st.penetration_by, &key));
                    if count >= 1 {
                        bad_floor(owner, count, &h, key);
                    }
                }
            }
        }
        _ => {}
    }
}

/// A wild dino entering `ResolvePenetrationImpl` with failed floor depenetrations: what its sweep
/// started inside, so A/B runs show which geometry answers differently from stock.
fn hit_key(h: &PenetrationHit) -> String {
    let mesh = reflect::get::<usize>(h.component, "StaticMesh").filter(|&m| m != 0).map(reflect::obj_name).unwrap_or_default();
    bad_floor_key(&reflect::class_name(h.component), &mesh, &reflect::class_name(h.actor))
}

/// Counts `key` in a summary map capped at `MAX_BAD_FLOOR_KEYS` keys.
fn bump(m: &mut BTreeMap<String, u64>, key: &str) {
    if m.len() < MAX_BAD_FLOOR_KEYS || m.contains_key(key) {
        *m.entry(key.to_string()).or_default() += 1;
    }
}

fn bad_floor(a: usize, count: i32, h: &PenetrationHit, key: String) {
    let comp_class = reflect::class_name(h.component);
    let actor_class = reflect::class_name(h.actor);
    let at = actor_location_arr(a).unwrap_or([0.0; 3]);
    let ids = (reflect::get::<u32>(a, "DinoID1").unwrap_or(0), reflect::get::<u32>(a, "DinoID2").unwrap_or(0));
    let class = reflect::class_name(a);
    let v3 = |v: [f32; 3]| format!("[{:.1},{:.1},{:.1}]", v[0], v[1], v[2]);
    with(|st| {
        bump(&mut st.bad_floor, &key);
        if st.bad_floor_rows >= MAX_BAD_FLOOR_ROWS {
            return;
        }
        st.bad_floor_rows += 1;
        st.buf.push_str(&format!(
            "{{\"t\":{},\"kind\":\"bad_floor\",\"ids\":\"{}:{}\",\"class\":\"{}\",\"count\":{count},\"x\":{:.0},\"y\":{:.0},\"z\":{:.0},\"hit\":{{\"blocking\":{},\"start_penetrating\":{},\"depth\":{:.2},\"normal\":{},\"impact\":{},\"item\":{},\"face\":{},\"body\":\"{:#x}\",\"component\":\"{}\",\"component_name\":\"{}\",\"actor\":\"{}\",\"key\":\"{}\"}}}}\n",
            now_unix_ms(),
            ids.0,
            ids.1,
            json_escape(&class),
            at[0],
            at[1],
            at[2],
            h.blocking,
            h.start_penetrating,
            h.depth,
            v3(h.normal),
            v3(h.impact),
            h.item,
            h.face,
            h.body,
            json_escape(&comp_class),
            json_escape(&reflect::obj_name(h.component)),
            json_escape(&actor_class),
            json_escape(&key),
        ));
    });
}

/// Who made a tapped call: native return addresses with names, and the Blueprint calls running.
struct Callers {
    frames: Vec<(usize, String)>,
    script: Vec<String>,
}

fn chain(r: &Regs) -> Callers {
    Callers {
        frames: tap_callers(r, CHAIN_DEPTH).into_iter().map(|a| (a, symbols::name_ready(a.saturating_sub(1)))).collect(),
        script: script_callers(r, SCRIPT_DEPTH),
    }
}

fn who(controller: usize, causer: usize) -> String {
    let pawn = reflect::get::<usize>(controller, "Pawn").filter(|&p| p != 0);
    let a = pawn.or((causer != 0).then_some(causer));
    let Some(a) = a else { return "nobody".into() };
    if reflect::is_a(a, "ShooterCharacter") {
        return format!("player {}", reflect::get_fstring(a, "PlayerName").unwrap_or_default());
    }
    let team = reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0);
    let kind = if team >= WILD_TEAM_MAX { "tame" } else { "wild" };
    format!("{kind} {}", reflect::class_name(a))
}

fn died(r: &Regs) {
    let by = who(r.rdx, r.rcx);
    let what = format!("{} {} dmg by {by}", r.xmm[0][0].round(), damage_type_name(r.rsi));
    let frames = chain(r);
    with(|st| {
        st.notes.entry(r.rdi).or_default().died = Some(what.clone());
    });
    row(r.rdi, "die", &frames, Some(&what), !by.starts_with("player") && !by.starts_with("tame"));
}

fn lifespan(r: &Regs) {
    let secs = r.xmm[0][0];
    let dead = reflect::get_bool(r.rdi, "bIsDead") == Some(true);
    // `SetLifeSpan(0)` clears the timer: only a positive span schedules a removal.
    with(|st| st.notes.entry(r.rdi).or_default().lifespan_s = (secs > 0.0).then_some(secs));
    if !dead && secs > 0.0 {
        let frames = chain(r);
        row(r.rdi, "lifespan_alive", &frames, Some(&format!("{secs:.0} s")), true);
    }
}

fn event(r: &Regs, a: usize, kind: &str) {
    let frames = chain(r);
    if kind == "fell_out" {
        with(|st| st.notes.entry(a).or_default().fell_out = true);
    }
    row(a, kind, &frames, None, true);
}

fn level(a: usize) -> i32 {
    let Some(s) = reflect::get::<usize>(a, "MyCharacterStatusComponent").filter(|&s| s != 0) else { return 0 };
    reflect::get::<i32>(s, "BaseCharacterLevel").unwrap_or(0) + i32::from(reflect::get::<u16>(s, "ExtraCharacterLevel").unwrap_or(0))
}

fn health(a: usize) -> (f32, f32) {
    let Some(s) = reflect::get::<usize>(a, "MyCharacterStatusComponent").filter(|&s| s != 0) else { return (0.0, 0.0) };
    (reflect::get::<f32>(s, "CurrentStatusValues").unwrap_or(0.0), reflect::get::<f32>(s, "MaxStatusValues").unwrap_or(0.0))
}

fn facts(a: usize, now: f64) -> Facts {
    let clocks = stasis_clocks(a);
    let since = |t: f64| (t > 0.0 && now >= t).then(|| now - t);
    Facts {
        dead: reflect::get_bool(a, "bIsDead") == Some(true),
        age_s: clocks.and_then(|c| since(c.1)),
        stasised_for_s: clocks.and_then(|c| since(c.0)),
        auto_destroy_s: reflect::get::<f32>(a, "StasisAutoDestroyInterval").unwrap_or(0.0),
        stasised_destroy_s: reflect::get::<f32>(a, "StasisedDestroyInterval").unwrap_or(0.0),
        outside_volume_destroy_s: reflect::get::<f32>(a, "OutsideOriginalNPCVolumeStasisDestroyInterval").unwrap_or(0.0),
        initial_lifespan_s: reflect::get::<f32>(a, "InitialLifeSpan").unwrap_or(0.0),
    }
}

/// One witness row for dino `a`; `loud` events print a journal line when near a player or alive.
fn row(a: usize, kind: &str, by: &Callers, detail: Option<&str>, loud: bool) {
    let frames = &by.frames;
    let now = world_time_seconds(game_world());
    let f = facts(a, now);
    let at = actor_location_arr(a).unwrap_or([0.0; 3]);
    let (hp, hp_max) = health(a);
    let ids = (reflect::get::<u32>(a, "DinoID1").unwrap_or(0), reflect::get::<u32>(a, "DinoID2").unwrap_or(0));
    let name = reflect::get_fstring(a, "DescriptiveName").filter(|s| !s.is_empty()).unwrap_or_else(|| reflect::class_name(a));
    let class = reflect::class_name(a);
    let lvl = level(a);
    let stasised = is_stasised(a);
    let last_hit = reflect::get::<f64>(a, "LastTookDamageTime").filter(|&t| t > 0.0 && now >= t).map(|t| now - t);
    let allow = reflect::get_bool(a, "bAllowAutoUnstasisDestroy");
    let names: Vec<String> = frames.iter().map(|(_, n)| n.clone()).collect();
    with(|st| {
        let notes = if kind == "destroy" { st.notes.remove(&a).unwrap_or_default() } else { st.notes.get(&a).cloned().unwrap_or_default() };
        if st.notes.len() > MAX_NOTES {
            st.notes.clear();
        }
        let cause = if kind == "destroy" { cause(&names, &by.script, &f, &notes) } else { kind.to_string() };
        let near = st
            .players
            .iter()
            .map(|(n, p)| (n, ((p[0] - at[0]).powi(2) + (p[1] - at[1]).powi(2) + (p[2] - at[2]).powi(2)).sqrt()))
            .min_by(|x, y| x.1.total_cmp(&y.1));
        if kind == "destroy" {
            *st.by_cause.entry(cause_kind(&cause).to_string()).or_default() += 1;
            *st.by_caller.entry(caller_key(&names, &by.script)).or_default() += 1;
            st.summary_dirty = true;
        }
        let opt = |v: Option<f64>| v.map_or("null".to_string(), |x| format!("{x:.1}"));
        let callers = frames
            .iter()
            .map(|(addr, n)| format!("[\"{addr:#x}\",\"{}\"]", json_escape(n)))
            .collect::<Vec<_>>()
            .join(",");
        let script = by.script.iter().map(|s| format!("\"{}\"", json_escape(s))).collect::<Vec<_>>().join(",");
        st.buf.push_str(&format!(
            "{{\"t\":{},\"world\":{now:.1},\"kind\":\"{kind}\",\"ids\":\"{}:{}\",\"class\":\"{}\",\"name\":\"{}\",\"level\":{lvl},\"dead\":{},\"hp\":{hp:.0},\"hp_max\":{hp_max:.0},\"x\":{:.0},\"y\":{:.0},\"z\":{:.0},\"stasised\":{stasised},\"age_s\":{},\"stasised_for_s\":{},\"last_hit_s\":{},\"auto_destroy_s\":{:.0},\"stasised_destroy_s\":{:.0},\"outside_volume_destroy_s\":{:.0},\"allow_unstasis_destroy\":{},\"near\":{},\"detail\":{},\"notes\":{{\"died\":{},\"fell_out\":{},\"lifespan_s\":{}}},\"cause\":\"{}\",\"script\":[{script}],\"callers\":[{callers}]}}\n",
            now_unix_ms(),
            ids.0,
            ids.1,
            json_escape(&class),
            json_escape(&name),
            f.dead,
            at[0],
            at[1],
            at[2],
            opt(f.age_s),
            opt(f.stasised_for_s),
            opt(last_hit),
            f.auto_destroy_s,
            f.stasised_destroy_s,
            f.outside_volume_destroy_s,
            allow.map_or("null".to_string(), |b| b.to_string()),
            near.map_or("null".to_string(), |(n, d)| format!("{{\"player\":\"{}\",\"m\":{:.0}}}", json_escape(n), d / 100.0)),
            detail.map_or("null".to_string(), |d| format!("\"{}\"", json_escape(d))),
            notes.died.as_deref().map_or("null".to_string(), |d| format!("\"{}\"", json_escape(d))),
            notes.fell_out,
            notes.lifespan_s.map_or("null".to_string(), |s| format!("{s:.0}")),
            json_escape(&cause),
        ));
        let seen = near.is_some_and(|(_, d)| d <= NEAR_CM);
        let notable = kind == "fell_out" || kind == "lifespan_alive" || (kind == "destroy" && !f.dead) || seen;
        if loud && notable && st.limit.allow(now_unix_ms()) {
            let close = near.map_or(String::new(), |(n, d)| format!(", {n} {:.0} m away", d / 100.0));
            let state = if f.dead { "dead" } else { "alive" };
            let hp_pct = if hp_max > 0.0 { 100.0 * hp / hp_max } else { 0.0 };
            eprintln!(
                "livemods: witness: {kind} wild Lv{lvl} {name} ({class} {}:{}) {state} {hp_pct:.0}% hp{close}; cause {cause}; via {}",
                ids.0,
                ids.1,
                by.script.first().map(|s| format!("script {s}")).into_iter().chain(names.iter().take(4).cloned()).collect::<Vec<_>>().join(" < ")
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn stock_despawn_rules_name_themselves() {
        let f = Facts { age_s: Some(9000.0), stasised_for_s: Some(4000.0), auto_destroy_s: 7200.0, ..Default::default() };
        let c = cause(&frames(&["AActor::Destroy+0x2f", "APrimalDinoCharacter::Stasis+0x1b3", "UWorld::Tick+0x88"]), &[], &f, &Notes::default());
        assert_eq!(cause_kind(&c), "stasis-age", "{c}");
        let c = cause(&frames(&["AActor::Destroy+0x2f", "APrimalDinoCharacter::HandleUnstasised+0x99c"]), &[], &f, &Notes::default());
        assert_eq!(cause_kind(&c), "unstasis-age", "{c}");
        let parked = Facts { stasised_for_s: Some(4000.0), outside_volume_destroy_s: 3600.0, ..Default::default() };
        let c = cause(&frames(&["APrimalDinoCharacter::HandleUnstasised+0x5f0"]), &[], &parked, &Notes::default());
        assert_eq!(cause_kind(&c), "unstasis-outside-spawn-volume", "{c}");
        let c = cause(&frames(&["APrimalDinoCharacter::HandleUnstasised+0x6a0"]), &[], &Facts::default(), &Notes::default());
        assert_eq!(cause_kind(&c), "unstasis-overpopulation", "{c}");
        let stuck = frames(&["AActor::Destroy+0x48", "UShooterCharacterMovement::ResolvePenetrationImpl+0x6cd", "UCharacterMovementComponent::PhysWalking+0x1a30"]);
        assert_eq!(cause_kind(&cause(&stuck, &[], &Facts::default(), &Notes::default())), "stuck-in-floor");
    }

    #[test]
    fn earlier_events_explain_a_destroy_with_no_despawn_rule_on_the_stack() {
        let plain = frames(&["AActor::Destroy+0x2f", "exe:0xa1b2c3", "UWorld::Tick+0x88"]);
        let died = Notes { died: Some("812 DmgType_Melee dmg by wild Spino_Character_BP_C".into()), ..Default::default() };
        assert_eq!(cause(&plain, &[], &Facts { dead: true, ..Default::default() }, &died), "corpse: 812 DmgType_Melee dmg by wild Spino_Character_BP_C");
        assert_eq!(cause_kind(&cause(&plain, &[], &Facts::default(), &Notes { fell_out: true, ..Default::default() })), "fell-out-of-world");
        assert_eq!(cause(&plain, &[], &Facts::default(), &Notes::default()), "destroyed-by: exe:0xa1b2c3");
        assert_eq!(decider(&frames(&["UWorld::DestroyActor+0x10", "AActor::Destroy+0x2f"])), "?");
        let timer = frames(&["AActor::Destroy+0x48", "FTimerManager::Tick+0x1c9", "UWorld::Tick+0xe4a"]);
        let gacha = Facts { initial_lifespan_s: 3600.0, ..Default::default() };
        assert_eq!(cause(&timer, &[], &gacha, &Notes::default()), "lifespan: InitialLifeSpan 3600 s ran out");
    }

    #[test]
    fn a_blueprint_destroy_names_the_script_call() {
        let vm = frames(&["AActor::Destroy+0x48", "UFunction::Invoke+0x1f3", "UObject::CallFunction+0xaa"]);
        let script = frames(&["Spawner_BP_C.CullDinos > K2_DestroyActor", "Spawner_BP_C.ExecuteUbergraph_Spawner_BP"]);
        assert_eq!(cause(&vm, &script, &Facts::default(), &Notes::default()), "destroyed-by: script Spawner_BP_C.CullDinos > K2_DestroyActor");
        assert_eq!(caller_key(&vm, &script), "script Spawner_BP_C.CullDinos");
        assert_eq!(caller_key(&vm, &[]), "UFunction::Invoke");
    }

    #[test]
    fn penetrations_count_toward_the_stuck_in_floor_limit() {
        let mut p = Penetrations::default();
        for n in [0, 4, 5, 10, 11, 12] {
            p.add(n);
        }
        assert_eq!(p, Penetrations { calls: 6, half_limit: 4, past_limit: 2, max: 12 });
        assert_eq!(p.json(), r#"{"wild_calls":6,"half_limit":4,"past_limit":2,"max":12}"#);
    }

    #[test]
    fn bad_floors_name_the_mesh_or_the_actor() {
        assert_eq!(bad_floor_key("InstancedStaticMeshComponent", "SM_Rock_01", "StaticMeshActor"), "InstancedStaticMeshComponent SM_Rock_01");
        assert_eq!(bad_floor_key("LandscapeHeightfieldCollisionComponent", "", "Landscape"), "LandscapeHeightfieldCollisionComponent");
        assert_eq!(bad_floor_key("", "", "Landscape"), "actor Landscape");
        assert_eq!(bad_floor_key("", "", ""), "actor none");
    }

    #[test]
    fn journal_lines_are_capped_per_minute() {
        let mut l = Limiter::default();
        let sent = (0..100).filter(|_| l.allow(120_000)).count();
        assert_eq!(sent as u32, JOURNAL_PER_MINUTE);
        assert_eq!(l.dropped, 100 - JOURNAL_PER_MINUTE);
        assert!(l.allow(180_000), "a new minute starts over");
    }
}
