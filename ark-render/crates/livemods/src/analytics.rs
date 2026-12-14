//! Per-map player analytics JSONL logger driven by 1 Hz player polling and arkfix gameplay taps;
//! `witness` logs every wild dino removal from the same taps.
pub(crate) mod witness;

use crate::players::{self, Player};
use ark_contracts::kv::{json_escape, now_unix_ms};
use ark_contracts::paths::ANALYTICS_PROBE;
use ark_server_abi::abi::{
    Regs, TAP_CRAFTED, TAP_DAMAGE, TAP_DIE, TAP_ENGRAM, TAP_HARVEST, TAP_LEVEL_UP, TAP_PLACE, TAP_TAME,
};
use ark_server_abi::offsets::{CLASS_CDO, OBJ_CLASS, OBJ_NAME, WILD_TEAM_MAX};
use ark_server_abi::reflect;
use ark_server_abi::ue::{WeakPtr, weak_get};
use ark_server_abi::watch::Changed;
use ark_server_abi::world::actor_location_arr;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

const STATS: [&str; 12] = [
    "Health", "Stamina", "Torpidity", "Oxygen", "Food", "Water", "Temperature", "Weight", "Melee", "Speed", "Fortitude",
    "Crafting",
];

struct Seen {
    joined_ms: u64,
    level: i32,
    riding: String,
    last_pos_ms: u64,
}

#[derive(Default)]
struct Sum {
    n: u64,
    v: f64,
}

struct State {
    dir: PathBuf,
    buf: String,
    last_poll: Option<Instant>,
    last_minute: Instant,
    seen: HashMap<String, Seen>,
    inventories: Vec<(usize, String)>,
    sums: HashMap<(&'static str, String, String, String), Sum>,
    cost_ns: u64,
    taps: u64,
    probe: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn day(ms: u64) -> String {
    let z = (ms / 86_400_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn line(st: &mut State, kind: &str, fields: &str) {
    st.buf.push_str(&format!("{{\"t\":{},\"k\":\"{kind}\"{fields}}}\n", now_unix_ms()));
}

fn add(st: &mut State, kind: &'static str, player: &str, a: &str, b: &str, v: f64) {
    let s = st.sums.entry((kind, player.to_string(), a.to_string(), b.to_string())).or_default();
    s.n += 1;
    s.v += v;
}

fn flush(st: &mut State) {
    if st.buf.is_empty() {
        return;
    }
    let dir = st.dir.join("analytics");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{}.jsonl", day(now_unix_ms()))))
    {
        let _ = f.write_all(st.buf.as_bytes());
    }
    st.buf.clear();
}

fn level(character: usize) -> i32 {
    let Some(status) = reflect::get::<usize>(character, "MyCharacterStatusComponent").filter(|&s| s != 0) else { return 0 };
    reflect::get::<i32>(status, "BaseCharacterLevel").unwrap_or(0) + i32::from(reflect::get::<u16>(status, "ExtraCharacterLevel").unwrap_or(0))
}

fn team(actor: usize) -> i32 {
    reflect::get::<i32>(actor, "TargetingTeam").unwrap_or(0)
}

fn creature_name(actor: usize) -> String {
    reflect::get_fstring(actor, "DescriptiveName")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| reflect::class_name(actor))
}

fn item_name(item: usize) -> String {
    reflect::get_fstring(item, "DescriptiveNameBase")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| reflect::class_name(item))
}

fn item_class_name(class: usize) -> String {
    if class == 0 {
        return String::new();
    }
    let cdo = unsafe { *((class + CLASS_CDO) as *const usize) };
    if cdo != 0 && unsafe { *((cdo + OBJ_CLASS) as *const usize) } == class {
        return item_name(cdo);
    }
    reflect::name(unsafe { *((class + OBJ_NAME) as *const i32) }).unwrap_or_default()
}

fn riding(pawn: usize) -> usize {
    reflect::get::<WeakPtr>(pawn, "RidingDino").map_or(0, |w| weak_get(&w))
}

fn weapon(pawn: usize) -> String {
    if pawn == 0 {
        return String::new();
    }
    let dino = riding(pawn);
    if dino != 0 {
        return format!("riding {}", creature_name(dino));
    }
    let item = reflect::get::<usize>(pawn, "CurrentWeapon")
        .filter(|&w| w != 0)
        .and_then(|w| reflect::get::<usize>(w, "AssociatedPrimalItem"))
        .filter(|&i| i != 0);
    item.map_or_else(|| "fists".to_string(), item_name)
}

enum Who {
    Player { name: String, pawn: usize },
    Tame { owner: String, name: String, level: i32 },
    Wild { name: String, level: i32 },
    Other(String),
}

impl Who {
    fn label(&self) -> String {
        match self {
            Who::Player { name, .. } => name.clone(),
            Who::Tame { owner, name, .. } => format!("{name} ({owner})"),
            Who::Wild { name, .. } => name.clone(),
            Who::Other(s) => s.clone(),
        }
    }
}

fn who_actor(a: usize) -> Who {
    if a == 0 {
        return Who::Other(String::new());
    }
    if reflect::is_a(a, "ShooterCharacter") {
        return Who::Player { name: reflect::get_fstring(a, "PlayerName").unwrap_or_default(), pawn: a };
    }
    if reflect::is_a(a, "PrimalDinoCharacter") {
        let (name, level) = (creature_name(a), level(a));
        if team(a) >= WILD_TEAM_MAX {
            let owner = reflect::get_fstring(a, "TamerString").filter(|s| !s.is_empty()).unwrap_or_else(|| "tribe".into());
            return Who::Tame { owner, name, level };
        }
        return Who::Wild { name, level };
    }
    Who::Other(reflect::class_name(a))
}

fn who_controller(c: usize) -> Option<Who> {
    if c == 0 {
        return None;
    }
    if reflect::is_a(c, "ShooterPlayerController") {
        let name = reflect::get::<usize>(c, "PlayerState")
            .filter(|&s| s != 0)
            .and_then(|s| reflect::get_fstring(s, "PlayerName"))
            .unwrap_or_default();
        let pawn = reflect::get::<usize>(c, "Pawn").unwrap_or(0);
        return Some(Who::Player { name, pawn });
    }
    reflect::get::<usize>(c, "Pawn").filter(|&p| p != 0).map(who_actor)
}

fn damage_type(event: usize) -> String {
    if event == 0 {
        return String::new();
    }
    // `FDamageEvent::DamageTypeClass` sits at +0x18 (after Impulse/OriginalDamage/InstanceBodyIndex).
    let class = unsafe { *((event + 0x18) as *const usize) };
    if class == 0 {
        return String::new();
    }
    let n = reflect::name(unsafe { *((class + OBJ_NAME) as *const i32) }).unwrap_or_default();
    n.trim_start_matches("DmgType_").trim_end_matches("_C").to_string()
}

fn attacker(controller: usize, causer: usize, event: usize) -> Who {
    match who_controller(controller) {
        Some(w) => w,
        None if causer != 0 && !matches!(who_actor(causer), Who::Other(_)) => who_actor(causer),
        None => Who::Other(damage_type(event)),
    }
}

fn inventory_owner(st: &State, inv: usize) -> Option<String> {
    st.inventories.iter().find(|(i, _)| *i == inv).map(|(_, p)| p.clone())
}

fn poll(st: &mut State, gm: usize) {
    let t = now_unix_ms();
    let on: Vec<Player> = players::connected(gm);
    st.inventories.clear();
    let mut present = Vec::new();
    for p in on {
        let name = players::name(p);
        if name.is_empty() {
            continue;
        }
        let pawn = reflect::get::<usize>(p.pc, "Pawn").unwrap_or(0);
        let alive = pawn != 0 && reflect::is_a(pawn, "ShooterCharacter");
        let dino = if alive { riding(pawn) } else { 0 };
        if alive {
            if let Some(inv) = reflect::get::<usize>(pawn, "MyInventoryComponent").filter(|&i| i != 0) {
                st.inventories.push((inv, name.clone()));
            }
            if let Some(inv) = (dino != 0)
                .then(|| reflect::get::<usize>(dino, "MyInventoryComponent"))
                .flatten()
                .filter(|&i| i != 0)
            {
                st.inventories.push((inv, name.clone()));
            }
        }
        let lvl = if alive { level(pawn) } else { 0 };
        let ride = if dino != 0 { creature_name(dino) } else { String::new() };
        present.push(name.clone());
        let mut out: Vec<(&str, String)> = vec![];
        match st.seen.get_mut(&name) {
            None => {
                out.push(("join", format!(",\"p\":\"{}\",\"l\":{lvl}", json_escape(&name))));
                st.seen.insert(name.clone(), Seen { joined_ms: t, level: lvl, riding: ride.clone(), last_pos_ms: 0 });
            }
            Some(s) => {
                if alive && lvl > s.level && s.level > 0 {
                    out.push(("lvl", format!(",\"p\":\"{}\",\"l\":{lvl}", json_escape(&name))));
                }
                if alive && lvl > 0 {
                    s.level = lvl;
                }
                if alive && ride != s.riding {
                    out.push(("ride", format!(",\"p\":\"{}\",\"c\":\"{}\"", json_escape(&name), json_escape(&ride))));
                    s.riding = ride.clone();
                }
            }
        }
        let s = st.seen.get_mut(&name).unwrap();
        if alive && t.saturating_sub(s.last_pos_ms) >= 10_000 {
            s.last_pos_ms = t;
            let at = if dino != 0 { dino } else { pawn };
            if let Some([x, y, z]) = actor_location_arr(at) {
                out.push((
                    "pos",
                    format!(",\"p\":\"{}\",\"x\":{x:.0},\"y\":{y:.0},\"z\":{z:.0},\"l\":{lvl},\"ride\":\"{}\"", json_escape(&name), json_escape(&ride)),
                ));
            }
        }
        for (k, f) in out {
            line(st, k, &f);
        }
    }
    let gone: Vec<String> = st.seen.keys().filter(|n| !present.contains(n)).cloned().collect();
    for name in gone {
        let s = st.seen.remove(&name).unwrap();
        let secs = t.saturating_sub(s.joined_ms) / 1000;
        line(st, "leave", &format!(",\"p\":\"{}\",\"s\":{secs}", json_escape(&name)));
    }
}

fn minute(st: &mut State) {
    let sums = std::mem::take(&mut st.sums);
    for ((kind, p, a, b), s) in sums {
        let f = format!(
            ",\"p\":\"{}\",\"a\":\"{}\",\"b\":\"{}\",\"n\":{},\"v\":{:.0}",
            json_escape(&p),
            json_escape(&a),
            json_escape(&b),
            s.n,
            s.v
        );
        line(st, kind, &f);
    }
    let f = format!(",\"us\":{},\"taps\":{},\"players\":{}", st.cost_ns / 1000, st.taps, st.seen.len());
    line(st, "cost", &f);
    st.cost_ns = 0;
    st.taps = 0;
}

/// Runs once per 100 ms livemods pass; polls connected players once per second.
pub fn tick(dir: &Path, gm: usize, ch: &Changed) {
    witness::tick(dir, gm);
    let t0 = Instant::now();
    STATE.with(|s| {
        let Ok(mut s) = s.try_borrow_mut() else { return };
        let st = s.get_or_insert_with(|| State {
            dir: dir.to_path_buf(),
            buf: String::new(),
            last_poll: None,
            last_minute: t0,
            seen: HashMap::new(),
            inventories: vec![],
            sums: HashMap::new(),
            cost_ns: 0,
            taps: 0,
            probe: false,
        });
        if ch.has(ANALYTICS_PROBE) {
            st.probe = st.dir.join(ANALYTICS_PROBE).exists();
        }
        if st.last_poll.is_some_and(|t| t0.duration_since(t).as_millis() < 1000) {
            return;
        }
        st.last_poll = Some(t0);
        poll(st, gm);
        if t0.duration_since(st.last_minute).as_secs() >= 60 {
            st.last_minute = t0;
            minute(st);
        }
        flush(st);
        st.cost_ns += t0.elapsed().as_nanos() as u64;
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn livemods_tap_v1(kind: u32, regs: *const Regs) {
    let t0 = Instant::now();
    let r = unsafe { &*regs };
    witness::on_tap(kind, r);
    if kind > TAP_HARVEST {
        return;
    }
    if kind == TAP_DAMAGE || kind == TAP_DIE {
        crate::vigil::on_tap(kind, r);
    }
    STATE.with(|s| {
        let Ok(mut s) = s.try_borrow_mut() else { return };
        let Some(st) = s.as_mut() else { return };
        st.taps += 1;
        match kind {
            TAP_DAMAGE => damage(st, r),
            TAP_DIE => die(st, r),
            TAP_TAME => {
                if let Some(Who::Player { name, .. }) = who_controller(r.rsi) {
                    let f = format!(",\"p\":\"{}\",\"c\":\"{}\",\"l\":{}", json_escape(&name), json_escape(&creature_name(r.rdi)), level(r.rdi));
                    line(st, "tame", &f);
                }
            }
            TAP_ENGRAM => {
                let name = reflect::get_fstring(r.rdi, "PlayerName").unwrap_or_default();
                let f = format!(",\"p\":\"{}\",\"c\":\"{}\"", json_escape(&name), json_escape(&item_class_name(r.rsi)));
                line(st, "engram", &f);
            }
            TAP_LEVEL_UP => {
                if let Some(Who::Player { name, pawn }) = who_controller(r.rdi) {
                    let own = pawn != 0 && reflect::get::<usize>(pawn, "MyCharacterStatusComponent") == Some(r.rsi);
                    let stat = STATS.get(r.rdx & 0xff).copied().unwrap_or("?");
                    let f = format!(",\"p\":\"{}\",\"on\":\"{}\",\"stat\":\"{stat}\"", json_escape(&name), if own { "self" } else { "creature" });
                    line(st, "levelup", &f);
                }
            }
            TAP_CRAFTED => {
                let inv = reflect::get::<WeakPtr>(r.rdi, "OwnerInventory").map_or(0, |w| weak_get(&w));
                let who = inventory_owner(st, inv).unwrap_or_else(|| "crafting station".into());
                add(st, "craft", &who, &item_name(r.rdi), "", 1.0);
            }
            TAP_PLACE => {
                if let Some(Who::Player { name, pawn }) = who_controller(r.rdi) {
                    add(st, "build", &name, &weapon(pawn), "", 1.0);
                }
            }
            TAP_HARVEST => {
                if let Some(who) = inventory_owner(st, r.rsi) {
                    let node = reflect::get_fstring(r.rdi, "DescriptiveName")
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| reflect::class_name(r.rdi));
                    add(st, "harvest", &who, &node, "", 1.0);
                }
            }
            _ => {}
        }
        st.cost_ns += t0.elapsed().as_nanos() as u64;
    });
}

fn damage(st: &mut State, r: &Regs) {
    let amount = r.xmm[0][0];
    if !(amount > 0.0) {
        return;
    }
    let victim = who_actor(r.rdi);
    let by = attacker(r.rdx, r.rcx, r.rsi);
    if matches!((&victim, &by), (Who::Wild { .. } | Who::Other(_), Who::Wild { .. } | Who::Other(_))) {
        if st.probe {
            add(st, "probe_dmg", "", &by.label(), &format!("{} ({})", victim.label(), damage_type(r.rsi)), amount as f64);
        }
        return;
    }
    let target = match &victim {
        Who::Wild { name, .. } => name.clone(),
        other => other.label(),
    };
    match &by {
        Who::Player { name, pawn } => add(st, "dmg_out", name, &weapon(*pawn), &target, amount as f64),
        Who::Tame { owner, name, .. } => add(st, "dmg_out", owner, &format!("tame {name}"), &target, amount as f64),
        _ => {}
    }
    let source = match &by {
        Who::Player { name, pawn } => format!("{name} ({})", weapon(*pawn)),
        Who::Other(s) if s.is_empty() => "unknown".into(),
        other => other.label(),
    };
    match &victim {
        Who::Player { name, .. } => add(st, "dmg_in", name, &source, "", amount as f64),
        Who::Tame { owner, name, .. } => add(st, "dmg_tame", owner, name, &source, amount as f64),
        _ => {}
    }
}

fn die(st: &mut State, r: &Regs) {
    let victim = who_actor(r.rdi);
    let by = attacker(r.rdx, r.rcx, r.rsi);
    if matches!((&victim, &by), (Who::Wild { .. } | Who::Other(_), Who::Wild { .. } | Who::Other(_))) {
        if st.probe {
            let lvl = if let Who::Wild { level, .. } = &victim { *level } else { 0 };
            let at = actor_location_arr(r.rdi).map_or(String::new(), |[x, y, z]| format!(",\"x\":{x:.0},\"y\":{y:.0},\"z\":{z:.0}"));
            let f = format!(
                ",\"v\":\"{}\",\"l\":{lvl},\"by\":\"{}\",\"w\":\"{}\",\"dmg\":{:.0}{at}",
                json_escape(&victim.label()),
                json_escape(&by.label()),
                json_escape(&damage_type(r.rsi)),
                r.xmm[0][0]
            );
            line(st, "probe_death", &f);
        }
        return;
    }
    let how = match &by {
        Who::Player { pawn, .. } => weapon(*pawn),
        _ => damage_type(r.rsi),
    };
    let at = actor_location_arr(r.rdi).map_or(String::new(), |[x, y, z]| format!(",\"x\":{x:.0},\"y\":{y:.0},\"z\":{z:.0}"));
    match &victim {
        Who::Player { name, pawn } => {
            let f = format!(",\"p\":\"{}\",\"by\":\"{}\",\"w\":\"{}\",\"l\":{}{at}", json_escape(name), json_escape(&by.label()), json_escape(&how), level(*pawn));
            line(st, "death", &f);
        }
        Who::Tame { owner, name, level } => {
            let f = format!(",\"p\":\"{}\",\"c\":\"{}\",\"l\":{level},\"by\":\"{}\"{at}", json_escape(owner), json_escape(name), json_escape(&by.label()));
            line(st, "tamedeath", &f);
        }
        _ => {}
    }
    let killer = match &by {
        Who::Player { name, .. } => Some((name.clone(), how.clone())),
        Who::Tame { owner, name, .. } => Some((owner.clone(), format!("tame {name}"))),
        _ => None,
    };
    if let Some((p, w)) = killer {
        let (v, l, wild) = match &victim {
            Who::Wild { name, level } => (name.clone(), *level, true),
            Who::Tame { name, level, .. } => (name.clone(), *level, false),
            other => (other.label(), 0, false),
        };
        let f = format!(",\"p\":\"{}\",\"v\":\"{}\",\"l\":{l},\"wild\":{wild},\"w\":\"{}\"{at}", json_escape(&p), json_escape(&v), json_escape(&w));
        line(st, "kill", &f);
    }
}

#[cfg(test)]
mod tests {
    use super::day;

    #[test]
    fn utc_day() {
        assert_eq!(day(0), "1970-01-01");
        assert_eq!(day(1_796_601_600_000), "2026-12-07");
        assert_eq!(day(951_782_400_000), "2000-02-29");
    }
}
