//! `parity-wake.req`: which way of standing in for a player makes wild dinos near a spot wake and
//! move. Each listed mode hovers `secs` at its own seeded wild-dino spot and writes one
//! `parity-wake.jsonl` row a second: dinos within `NEAR_CM`, how many are stasised, have an AI
//! controller (and whether it is stasised), moved, have a movement velocity, have a target. Testmaps
//! only. The measured answer is `ark_server_abi::sim::WILD_AI_WAKE`.
use super::{MOVE_CM, NEAR_CM, dist, rank_dinos};
use ark_contracts::paths::is_prod_map;
use ark_server_abi::reflect;
use ark_server_abi::sim::{is_stasised, low_fps_when_empty, set_low_fps_when_empty, mark_controlled_now, tick_stasis_at, unstasis_actor};
use ark_server_abi::ue::{FVector, gframe_counter, is_canonical_ptr, is_pending_kill};
use ark_server_abi::world::{actor_root_location, for_each_actor, game_world};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

pub const WAKE_REQ: &str = "parity-wake.req";
pub const WAKE_JSONL: &str = "parity-wake.jsonl";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// Nothing: the spot's baseline.
    None,
    /// `TickStasisForCharacter(world, 0, spot)` every tick.
    Bare,
    /// A stand-in pawn at the spot plus `TickStasisForCharacter(world, pawn, spot)` every tick.
    Pawn,
    /// Every dino near the spot (and its controller) unstasised and stamped every tick.
    Direct,
    /// `Direct` plus the stand-in pawn at the spot.
    DirectPawn,
    /// The pawn kept out of stasis every tick, plus `TickStasisForCharacter(world, pawn, spot)`.
    PawnAwake,
    /// The near dinos unstasised once, on the mode's first sample, then left to the game.
    DirectOnce,
    /// The pawn counts as a character that had a controller this instant
    /// (`TimeSinceLastController` = now), plus `TickStasisForCharacter(world, pawn, spot)`.
    Caster,
    /// `Caster` without our `TickStasisForCharacter` call.
    CasterOnly,
    /// A player controller (the game mode's class, no connection) spawned at the spot and teleported
    /// there every tick: `FStasisGrid::UpdateStasisGrid` takes its viewers from the world settings'
    /// player-controller list, not from pawns.
    Pc,
    /// `Pc` plus the stand-in pawn and our `TickStasisForCharacter(world, pawn, spot)`.
    PcPawn,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        Some(match s {
            "none" => Mode::None,
            "bare" => Mode::Bare,
            "pawn" => Mode::Pawn,
            "direct" => Mode::Direct,
            "direct_pawn" => Mode::DirectPawn,
            "pawn_awake" => Mode::PawnAwake,
            "direct_once" => Mode::DirectOnce,
            "caster" => Mode::Caster,
            "caster_only" => Mode::CasterOnly,
            "pc" => Mode::Pc,
            "pc_pawn" => Mode::PcPawn,
            _ => return None,
        })
    }
    fn name(self) -> &'static str {
        match self {
            Mode::None => "none",
            Mode::Bare => "bare",
            Mode::Pawn => "pawn",
            Mode::Direct => "direct",
            Mode::DirectPawn => "direct_pawn",
            Mode::PawnAwake => "pawn_awake",
            Mode::DirectOnce => "direct_once",
            Mode::Caster => "caster",
            Mode::CasterOnly => "caster_only",
            Mode::Pc => "pc",
            Mode::PcPawn => "pc_pawn",
        }
    }
    fn pawn(self) -> bool {
        matches!(self, Mode::Pawn | Mode::DirectPawn | Mode::PawnAwake | Mode::Caster | Mode::CasterOnly | Mode::PcPawn)
    }
    fn pc(self) -> bool {
        matches!(self, Mode::Pc | Mode::PcPawn)
    }
    fn direct(self) -> bool {
        matches!(self, Mode::Direct | Mode::DirectPawn)
    }
}

/// `mode <m>[,<m>...]`, `secs N`, `seed N`.
pub fn parse_wake(text: &str) -> Result<(Vec<Mode>, u32, u64), String> {
    let (mut modes, mut secs, mut seed) = (Vec::new(), 30u32, 1u64);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (k, v) = line.split_once(char::is_whitespace).map(|(k, v)| (k, v.trim())).unwrap_or((line, ""));
        match k {
            "mode" => {
                for m in v.split(',') {
                    modes.push(Mode::parse(m.trim()).ok_or(format!("unknown wake mode '{m}'"))?);
                }
            }
            "secs" => secs = v.parse::<u32>().map_err(|_| format!("secs: '{v}'"))?.clamp(5, 600),
            "seed" => seed = v.parse().map_err(|_| format!("seed: '{v}'"))?,
            _ => return Err(format!("unknown {WAKE_REQ} key '{k}'")),
        }
    }
    if modes.is_empty() {
        return Err(format!("{WAKE_REQ} needs `mode <m>`"));
    }
    Ok((modes, secs, seed))
}

struct Wake {
    modes: Vec<Mode>,
    secs: u32,
    spots: Vec<[f32; 3]>,
    idx: usize,
    started: Instant,
    last_row: Option<Instant>,
    pawn: usize,
    near: Vec<usize>,
    prev: HashMap<usize, [f32; 3]>,
    /// Near dinos found stasised again at the start of a tick since the last row (direct modes).
    restasised: u32,
    woke_once: bool,
    /// The empty-map 3 Hz switch before the test (off during it, as on the parity route).
    idle_before: Option<bool>,
    last_frames: u64,
    /// The reflected `TimeSinceLastController` write worked (caster modes).
    caster_ok: bool,
    /// The spawned player controller (pc modes; 0 when none).
    pc: usize,
}

thread_local! {
    static WAKE: RefCell<Option<Wake>> = const { RefCell::new(None) };
}

fn append(dir: &Path, line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(WAKE_JSONL)) {
        let _ = writeln!(f, "{line}");
    }
}

fn loc(a: usize) -> Option<[f32; 3]> {
    actor_root_location(a).map(|v| [v.x, v.y, v.z])
}

fn is_dino(a: usize) -> bool {
    reflect::is_a(a, "PrimalDinoCharacter")
}

fn controller(a: usize) -> usize {
    reflect::get::<usize>(a, "Controller").filter(|&c| is_canonical_ptr(c)).unwrap_or(0)
}

fn speed(a: usize) -> f32 {
    reflect::get::<usize>(a, "CharacterMovement")
        .filter(|&c| is_canonical_ptr(c))
        .and_then(|cm| reflect::get::<[f32; 3]>(cm, "Velocity"))
        .map_or(0.0, |v| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt())
}

fn spot_vec(at: [f32; 3]) -> FVector {
    FVector { x: at[0] + 400.0, y: at[1], z: at[2] + 300.0 }
}

/// Every game tick from `parity_probe::on_tick`.
pub fn on_tick(dir: &Path) {
    WAKE.with(|cell| {
        let mut w = cell.borrow_mut();
        let req = dir.join(WAKE_REQ);
        if w.is_none()
            && let Ok(text) = std::fs::read_to_string(&req)
        {
            let _ = std::fs::remove_file(&req);
            if is_prod_map(Some(dir)) {
                eprintln!("parity: refused {WAKE_REQ} on a live map");
                return;
            }
            match parse_wake(&text) {
                Ok((modes, secs, seed)) => {
                    let world = game_world();
                    let mut wild = Vec::new();
                    for_each_actor(world, |a| {
                        if unsafe { !is_pending_kill(a) }
                            && is_dino(a)
                            && reflect::get::<i32>(a, "TargetingTeam").unwrap_or(0) < ark_server_abi::offsets::WILD_TEAM_MAX
                            && let Some(at) = loc(a)
                        {
                            let id = (reflect::get::<u32>(a, "DinoID1").unwrap_or(0) as u64) << 32 | reflect::get::<u32>(a, "DinoID2").unwrap_or(0) as u64;
                            wild.push((id, at));
                        }
                    });
                    let spots: Vec<[f32; 3]> = rank_dinos(seed, &wild).into_iter().take(modes.len()).map(|(_, at)| at).collect();
                    let _ = std::fs::remove_file(dir.join(WAKE_JSONL));
                    append(dir, &serde_json::json!({"kind": "wake-start", "modes": modes.iter().map(|m| m.name()).collect::<Vec<_>>(), "secs": secs, "spots": spots, "wild": wild.len()}).to_string());
                    let idle_before = low_fps_when_empty();
                    if idle_before.is_some() {
                        set_low_fps_when_empty(false);
                    }
                    *w = Some(Wake { modes, secs, spots, idx: 0, started: Instant::now(), last_row: None, pawn: 0, near: Vec::new(), prev: HashMap::new(), restasised: 0, woke_once: false, idle_before, last_frames: gframe_counter(), caster_ok: false, pc: 0 });
                }
                Err(e) => append(dir, &serde_json::json!({"kind": "error", "error": e}).to_string()),
            }
        }
        let Some(run) = w.as_mut() else { return };
        if !step(dir, run) {
            if run.pawn != 0 {
                crate::probe::destroy_stand_ins(game_world());
            }
            if run.pc != 0 {
                reflect::set::<usize>(run.pc, "Pawn", 0);
                crate::probe::destroy_actor(run.pc);
            }
            if let Some(before) = run.idle_before {
                set_low_fps_when_empty(before);
            }
            append(dir, &serde_json::json!({"kind": "wake-end"}).to_string());
            *w = None;
        }
    });
}

fn step(dir: &Path, w: &mut Wake) -> bool {
    let world = game_world();
    if world == 0 {
        return true;
    }
    let now = Instant::now();
    if now.duration_since(w.started).as_secs() >= w.secs as u64 {
        if w.pawn != 0 {
            crate::probe::destroy_stand_ins(world);
            w.pawn = 0;
        }
        if w.pc != 0 {
            reflect::set::<usize>(w.pc, "Pawn", 0);
            crate::probe::destroy_actor(w.pc);
            w.pc = 0;
        }
        w.idx += 1;
        w.started = now;
        w.last_row = None;
        w.near.clear();
        w.prev.clear();
        w.restasised = 0;
        w.woke_once = false;
    }
    let (Some(&mode), Some(&at)) = (w.modes.get(w.idx), w.spots.get(w.idx)) else { return false };
    if mode.pawn() && w.pawn == 0 {
        w.pawn = crate::probe::spawn_test_player(world, spot_vec(at));
    }
    if w.pawn != 0 {
        crate::probe::teleport(w.pawn, spot_vec(at));
        crate::probe::heal_player(w.pawn);
    }
    if mode.pc() && w.pc == 0 {
        w.pc = crate::probe::spawn_stand_in_controller(world, spot_vec(at));
    }
    if w.pc != 0 {
        crate::probe::teleport(w.pc, spot_vec(at));
    }
    match mode {
        Mode::PcPawn => {
            // The stasis grid's viewer test: a controller with a pawn (its focal point is the pawn).
            w.caster_ok = w.pc != 0 && w.pawn != 0 && reflect::set::<usize>(w.pc, "Pawn", w.pawn) && mark_controlled_now(world, w.pawn);
            tick_stasis_at(world, w.pawn, spot_vec(at));
        }
        Mode::Bare => {
            tick_stasis_at(world, 0, spot_vec(at));
        }
        Mode::Pawn => {
            tick_stasis_at(world, w.pawn, spot_vec(at));
        }
        Mode::PawnAwake => {
            unstasis_actor(w.pawn);
            tick_stasis_at(world, w.pawn, spot_vec(at));
        }
        Mode::Caster | Mode::CasterOnly => {
            w.caster_ok = mark_controlled_now(world, w.pawn);
            if mode == Mode::Caster {
                tick_stasis_at(world, w.pawn, spot_vec(at));
            }
        }
        _ => {}
    }
    if mode.direct() {
        w.restasised += w.near.iter().filter(|&&a| is_stasised(a)).count() as u32;
    }
    let once = mode == Mode::DirectOnce && !w.woke_once && !w.near.is_empty();
    if once {
        w.woke_once = true;
    }
    if mode.direct() || once {
        for &a in &w.near {
            unstasis_actor(a);
            let c = controller(a);
            if c != 0 {
                unstasis_actor(c);
            }
        }
    }
    if w.last_row.is_some_and(|t| now.duration_since(t).as_millis() < 1_000) {
        return true;
    }
    let dt = w.last_row.map_or(0.0, |t| now.duration_since(t).as_secs_f32());
    w.last_row = Some(now);
    let mut near = Vec::new();
    for_each_actor(world, |a| {
        if unsafe { !is_pending_kill(a) } && is_dino(a) && loc(a).is_some_and(|l| dist(l, at) <= NEAR_CM) {
            near.push(a);
        }
    });
    let (mut stasised, mut ctrl, mut ctrl_stasised, mut moved, mut vel, mut target, mut sleeping) = (0u32, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32);
    let mut next = HashMap::new();
    let mut sample = Vec::new();
    for &a in &near {
        let l = loc(a).unwrap_or_default();
        let st = is_stasised(a);
        let c = controller(a);
        let v = speed(a);
        let m = w.prev.get(&a).is_some_and(|p| dist(*p, l) > MOVE_CM && dt > 0.0);
        let tgt = c != 0 && reflect::get::<usize>(c, "Target").is_some_and(|t| t != 0);
        let sl = reflect::get_bool(a, "bIsSleeping").unwrap_or(false);
        stasised += st as u32;
        ctrl += (c != 0) as u32;
        ctrl_stasised += (c != 0 && is_stasised(c)) as u32;
        moved += m as u32;
        vel += (v > MOVE_CM) as u32;
        target += tgt as u32;
        sleeping += sl as u32;
        next.insert(a, l);
        if sample.len() < 4 {
            sample.push(serde_json::json!({"class": reflect::class_name(a), "st": st, "ctrl": c != 0, "ctrl_st": c != 0 && is_stasised(c), "v": v.round(), "moved": m, "tgt": tgt, "sleep": sl}));
        }
    }
    w.prev = next;
    w.near = near;
    let row = serde_json::json!({
        "kind": "wake", "mode": mode.name(), "t": now.duration_since(w.started).as_secs(),
        "near": w.near.len(), "stasised": stasised, "ctrl": ctrl, "ctrl_stasised": ctrl_stasised,
        "moved": moved, "vel": vel, "target": target, "sleeping": sleeping,
        "pawn": w.pawn != 0, "pawn_stasised": w.pawn != 0 && is_stasised(w.pawn), "restasised": w.restasised, "frames": gframe_counter().saturating_sub(w.last_frames), "caster_ok": w.caster_ok, "pc": w.pc != 0, "pc_player_state": w.pc != 0 && reflect::get::<usize>(w.pc, "PlayerState").is_some_and(|p| p != 0), "sample": sample,
    });
    w.last_frames = gframe_counter();
    w.restasised = 0;
    append(dir, &row.to_string());
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_request_parses_modes_and_rejects_unknown() {
        let (m, s, seed) = parse_wake("mode none,pawn,direct_pawn\nsecs 20\nseed 3\n").unwrap();
        assert_eq!((m, s, seed), (vec![Mode::None, Mode::Pawn, Mode::DirectPawn], 20, 3));
        assert!(parse_wake("mode fly").is_err());
        assert!(parse_wake("secs 20").is_err());
    }
}
