//! Arrow hits the player saw: the server's judge (the client half is
//! crates/ark-render/src/hitreg.rs, which says why arrows miss on the server).
//!
//! A player's game sends `arkmods hit <class> <x> <y> <z> <dx> <dy> <dz> <bone>` when its
//! own arrow strikes a wild creature. The server never takes that on trust: a claim only
//! counts through one of the player's real arrows on the server. Every server projectile
//! impact passes through `AShooterProjectile::OnImpact` (its exec thunk is wrapped, as
//! `rpc` does for RPCs), so the server knows where each of that player's arrows landed. A
//! claim is paired with the player's own arrow that landed closest in time (the claim
//! arrives about when the server's copy of the same arrow lands: both were fired half a
//! round trip apart and fly the same path), or, when none landed, with their oldest arrow
//! still flying (one that missed on the server flies on past the creature), and then:
//! - the server arrow struck that creature itself: the server already counted it;
//! - it struck another character, or landed short of the creature (something on the
//!   server stood in the way): refused;
//! - it struck another wild creature: that hit was held (see below), so it goes to the
//!   creature the player saw instead, through the same checks;
//! - the creature is not where the client saw it within the lag allowance, or out of a
//!   bow's range, or isn't a wild creature of the class the client named, or is already
//!   dead (the server's own arrow may have killed it first): refused;
//! - otherwise the same server arrow is handed the hit (`OnImpact` through `ProcessEvent`,
//!   moved to the point first), so the game's own code applies the arrow's damage, its
//!   body-part multiplier and the stuck arrow, once: `ImpactedActors` stops one arrow
//!   from striking one creature twice, and each server arrow serves one claim at most.
//!
//! The other way was rewinding creatures to the shooter's fire time on the server
//! (lag compensation). It needs every creature's position (and pose, for head shots) kept
//! for every tick near players, a sweep against that history for every arrow, and it
//! still disagrees with the screen wherever the client's smoothing differs. This judges
//! only hits a player saw, costs nothing per tick, and keeps every check on the server.
//!
//! A player who sends claims gets their arrows' hits on wild creatures held, not dealt, until
//! that arrow's claim arrives (about when the server's arrow lands: both copies were fired
//! half a round trip apart). Raptors charge in packs, and the server's arrow often strikes
//! a packmate standing where the player saw open air; dealing that hit at once would leave
//! the claim nothing to do but be refused. A held hit the claim doesn't take, or that no
//! claim comes for within `PAIR_WINDOW_S`, is dealt as the server flew it.
//!
//! Every verdict is counted in `<map>/hitreg.json`; each claim is a line in `hitreg.jsonl`.

/// Furthest a claimed hit may be from the shooter (a full-draw bow arrow's useful range).
pub const MAX_RANGE_CM: f32 = 15_000.0;
/// How far the creature may have moved between the client's view and the server's now.
pub const LAG_ALLOWANCE_CM: f32 = 1_000.0;
/// How much shorter than the claimed hit the server arrow may land (uneven ground).
pub const SHORT_ALLOWANCE_CM: f32 = 300.0;
/// How far apart in time a claim and the server's copy of the same arrow may land.
pub const PAIR_WINDOW_S: f32 = 1.2;
/// A claim waits this long for a server arrow that struck the creature itself before it
/// takes one that landed elsewhere.
pub const SETTLE_S: f32 = 0.3;

#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub class: String,
    pub seen_at: [f32; 3],
    pub local: [f32; 3],
    pub bone: String,
    /// Where that bone was, relative to the creature, on the player's screen (newer DLLs).
    pub bone_local: Option<[f32; 3]>,
    /// Where the creature's mesh sat on its capsule on the player's screen (newer DLLs):
    /// the client eases a moved creature's mesh toward where the server put it.
    pub mesh_local: Option<[f32; 3]>,
}

/// A client's `arkmods hit ...`.
pub fn parse(text: &str) -> Option<Claim> {
    let rest = text.trim().strip_prefix("arkmods hit ")?;
    let v: Vec<&str> = rest.split(' ').collect();
    let [class, x, y, z, dx, dy, dz, bone] = *v.get(..8)? else { return None };
    let f = |s: &str| s.parse::<f32>().ok().filter(|v| v.is_finite() && v.abs() < 1e7);
    let ok = |s: &str| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    (ok(class) && ok(bone)).then_some(())?;
    let (bone_local, mesh_local) = match v[8..] {
        [] => (None, None),
        [bx, by, bz] => (Some([f(bx)?, f(by)?, f(bz)?]), None),
        [bx, by, bz, mx, my, mz] => (Some([f(bx)?, f(by)?, f(bz)?]), Some([f(mx)?, f(my)?, f(mz)?])),
        _ => return None,
    };
    Some(Claim { class: class.into(), seen_at: [f(x)?, f(y)?, f(z)?], local: [f(dx)?, f(dy)?, f(dz)?], bone: bone.into(), bone_local, mesh_local })
}

/// A point given relative to a creature (turned by its yaw, degrees) back in the world.
pub fn to_world(at: [f32; 3], yaw_deg: f32, local: [f32; 3]) -> [f32; 3] {
    let (s, c) = yaw_deg.to_radians().sin_cos();
    [at[0] + local[0] * c - local[1] * s, at[1] + local[0] * s + local[1] * c, at[2] + local[2]]
}

/// A world point relative to a creature at `at`, turned into its frame by its yaw (degrees).
pub fn to_local(at: [f32; 3], yaw_deg: f32, world: [f32; 3]) -> [f32; 3] {
    let (s, c) = yaw_deg.to_radians().sin_cos();
    let d = [world[0] - at[0], world[1] - at[1], world[2] - at[2]];
    [d[0] * c + d[1] * s, -d[0] * s + d[1] * c, d[2]]
}

fn dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Handed to the server arrow.
    Apply,
    /// The server's own arrow struck the creature.
    ServerCounted,
    /// No wild creature of that class near where the client saw it.
    NoTarget,
    /// The creature is already dead on the server.
    Dead,
    /// Farther from the shooter than a bow shoots.
    TooFar,
    /// The server arrow struck another character first.
    OtherCharacter,
    /// The server arrow landed short: something stood between shooter and creature.
    Blocked,
    /// No server arrow of this player's landed near that time.
    NoServerArrow,
    /// The server's arrow struck another wild creature; its held hit went to this one.
    Redirected,
}

impl Verdict {
    pub fn key(self) -> &'static str {
        match self {
            Verdict::Apply => "applied",
            Verdict::ServerCounted => "server_counted",
            Verdict::NoTarget => "no_target",
            Verdict::Dead => "dead",
            Verdict::TooFar => "too_far",
            Verdict::OtherCharacter => "other_character",
            Verdict::Blocked => "blocked",
            Verdict::NoServerArrow => "no_server_arrow",
            Verdict::Redirected => "redirected",
        }
    }
}

/// Where the paired server arrow landed, or where it is if it is still flying.
#[derive(Clone, Copy, Debug)]
pub struct Landing {
    pub point: [f32; 3],
    pub on_target: bool,
    pub on_other_character: bool,
    pub in_flight: bool,
    /// It struck a wild creature and the server is holding that hit for this claim.
    pub held: bool,
}

/// The verdict for a claimed hit at `point` on a creature found by the server, shot from
/// `shooter`, given where the paired server arrow landed.
pub fn judge(shooter: [f32; 3], point: [f32; 3], landing: Landing) -> Verdict {
    if landing.on_target {
        return Verdict::ServerCounted;
    }
    // A held hit on another creature dealt nothing yet, so it can still go to this one.
    if landing.on_other_character && !landing.held {
        return Verdict::OtherCharacter;
    }
    let reach = dist(shooter, point);
    if reach > MAX_RANGE_CM {
        return Verdict::TooFar;
    }
    // An arrow still flying has struck nothing yet, so nothing stood in its way; one held
    // on a creature struck that creature, which stands elsewhere on the player's screen.
    if !landing.in_flight && !landing.held && dist(shooter, landing.point) < reach - SHORT_ALLOWANCE_CM {
        return Verdict::Blocked;
    }
    Verdict::Apply
}

/// What becomes of a held server hit once its claim is judged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldHit {
    /// Dealt to the creature the player saw, instead of the one the server's arrow struck.
    GoesToClaimed,
    /// Dealt as the server flew it.
    Stands,
}

pub fn held_hit(v: Verdict) -> HeldHit {
    if v == Verdict::Apply { HeldHit::GoesToClaimed } else { HeldHit::Stands }
}

#[cfg(target_os = "linux")]
pub use live::{bone_world, client_command, location_yaw, settle_if_waiting, tick};

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::reflect::{self, WeakPtr};
    use crate::rpc::{self, Wrapped};
    use crate::players::{self, Player};
    use std::cell::{Cell, RefCell};
    use std::collections::{BTreeMap, VecDeque};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    /// `UObject::ProcessEvent`, slot 61 of every Itanium vtable here (Windows 60, plus the
    /// second destructor); checked against the class object's own table before use.
    const PROCESS_EVENT: usize = 0x1d34e20;
    const SLOT_PROCESS_EVENT: usize = 61;
    /// `FWeakObjectPtr::operator=(const UObject*)`.
    const WEAK_ASSIGN: usize = 0x1d56970;
    /// `FName::FName(FName* out, const char*, EFindName, bool bSplitName)`.
    const FNAME_INIT_ANSI: usize = 0x1c89460;
    const PROLOGUES: [(usize, &[u8]); 3] = [
        (PROCESS_EVENT, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0xa0, 0x00]),
        (WEAK_ASSIGN, &[0x55, 0x48, 0x89, 0xe5, 0x41, 0x57, 0x41, 0x56, 0x53, 0x50, 0x49, 0x89, 0xfe, 0x48, 0x85, 0xf6]),
        (FNAME_INIT_ANSI, &[0x89, 0xd0, 0x31, 0xd2, 0x41, 0xb8, 0x01, 0x00, 0x00, 0x00]),
    ];
    /// `FFrame::Node` and `FFrame::Locals` (ShooterGameServer.pdb; the same GCC layout).
    const FRAME_NODE: usize = 0x10;
    const FRAME_CODE: usize = 0x20;
    const FRAME_LOCALS: usize = 0x28;
    const OBJ_CLASS: usize = 0x10;
    const OBJ_NAME: usize = 0x18;
    const STRUCT_SUPER: usize = 0x30;
    const STRUCT_PROPERTY_LINK: usize = 0x60;
    const FIELD_NAME: usize = 0x18;
    const PROP_OFFSET: usize = 0x4c;
    const PROP_LINK_NEXT: usize = 0x50;
    const STRUCT_PROP_STRUCT: usize = 0x70;
    const WORLD_LEVELS: usize = 0x270;
    const LEVEL_ACTORS: usize = 0x88;
    const WILD_TEAM_MAX: i32 = 50_000;

    static ORIG_ON_IMPACT: AtomicUsize = AtomicUsize::new(0);

    /// Where the parts of `OnImpact`'s parameters and of an `FHitResult` are, from the
    /// engine's reflection.
    #[derive(Clone, Copy, Debug)]
    struct Layout {
        func: usize,
        hit: usize,
        from_rep: (usize, u8),
        blocking: (usize, u8),
        time: usize,
        location: usize,
        normal: usize,
        impact_point: usize,
        impact_normal: usize,
        trace_start: usize,
        trace_end: usize,
        actor: usize,
        component: usize,
        bone: usize,
    }

    struct ServerLanding {
        at: Instant,
        pawn: usize,
        arrow: WeakPtr,
        actor: usize,
        point: [f32; 3],
        on_character: bool,
        used: bool,
        /// `OnImpact`'s parameters, when this hit on a wild creature is held for a claim.
        held: Option<Vec<u8>>,
    }

    struct Pending {
        at: Instant,
        pawn: usize,
        claim: Claim,
        by: String,
        /// When the claim arrived (about when the server's copy of the arrow got there): how
        /// far the creature is from where the player saw it, and how far the struck bone is
        /// from where it was on the player's screen, relative to the creature (cm).
        gap: (Option<f32>, Option<f32>),
        /// More fields for its record line: the creature's speed and send rate, and what the
        /// server's arrow struck when it was not this creature.
        extra: String,
    }

    #[derive(Default)]
    struct State {
        dir: Option<PathBuf>,
        layout: Option<Layout>,
        landings: VecDeque<ServerLanding>,
        claims: VecDeque<Pending>,
        counts: BTreeMap<&'static str, u64>,
        /// Arrows still flying that a claim was paired with: their landing serves no other.
        taken: VecDeque<WeakPtr>,
        /// Player controllers that have sent a claim: their arrows' hits are held for them.
        claimers: std::collections::HashSet<usize>,
        tries: u32,
        installed: bool,
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
        /// Set while this module hands a hit to an arrow, so its own call isn't a landing.
        static APPLYING: Cell<bool> = const { Cell::new(false) };
    }

    fn prologues_match() -> bool {
        PROLOGUES.iter().all(|(a, p)| unsafe { std::slice::from_raw_parts(*a as *const u8, p.len()) } == *p)
    }

    fn property(ustruct: usize, field: &str) -> usize {
        let mut p = unsafe { *((ustruct + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..4096 {
            if p == 0 || reflect::name(unsafe { *((p + FIELD_NAME) as *const i32) }).as_deref() == Some(field) {
                return p;
            }
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        0
    }

    /// The layout, or the first part the engine's reflection doesn't have.
    fn layout(func: usize) -> Result<Layout, &'static str> {
        // `OnImpact(const FHitResult& HitResult, bool bFromReplication)`.
        let hit_prop = property(func, "HitResult");
        if hit_prop == 0 {
            return Err("HitResult");
        }
        let hit = unsafe { *((hit_prop + PROP_OFFSET) as *const i32) } as usize;
        let s = unsafe { *((hit_prop + STRUCT_PROP_STRUCT) as *const usize) };
        let off = |f: &'static str| reflect::struct_field_offset(s, f).ok_or(f);
        Ok(Layout {
            func,
            hit,
            from_rep: reflect::struct_bool_spec(func, "bFromReplication").ok_or("bFromReplication")?,
            blocking: reflect::struct_bool_spec(s, "bBlockingHit").ok_or("bBlockingHit")?,
            time: off("Time")?,
            location: off("Location")?,
            normal: off("Normal")?,
            impact_point: off("ImpactPoint")?,
            impact_normal: off("ImpactNormal")?,
            trace_start: off("TraceStart")?,
            trace_end: off("TraceEnd")?,
            actor: off("Actor")?,
            component: off("Component")?,
            bone: off("BoneName")?,
        })
    }

    /// Each livemods pass (10 a second): installs the hooks once the classes exist.
    pub fn tick(dir: &Path) {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if st.dir.is_none() {
                st.dir = Some(dir.to_path_buf());
            }
            if !st.installed {
                install(&mut st);
            }
        });
    }

    /// Every game-mode tick, while a claim or landing is waiting: settles claims and
    /// forgets old landings. Nothing waiting costs one borrow.
    pub fn settle_if_waiting() {
        if STATE.with(|s| s.try_borrow().is_ok_and(|st| !st.claims.is_empty() || !st.landings.is_empty())) {
            settle();
        }
    }

    fn install(st: &mut State) {
        st.tries += 1;
        if st.tries > 8 * crate::RETRY_PASSES || st.tries % crate::RETRY_PASSES != 1 {
            return;
        }
        if !prologues_match() {
            eprintln!("livemods: hitreg: a function's prologue differs in this build; off");
            st.tries = u32::MAX;
            return;
        }
        let class = rpc::find_class("ShooterProjectile");
        if class == 0 {
            return;
        }
        let vt = unsafe { *(class as *const *const usize) };
        if unsafe { *vt.add(SLOT_PROCESS_EVENT) } != PROCESS_EVENT {
            eprintln!("livemods: hitreg: ProcessEvent isn't slot {SLOT_PROCESS_EVENT}; off");
            st.tries = u32::MAX;
            return;
        }
        let func = rpc::find_function(class, "OnImpact");
        let l = match if func == 0 { Err("OnImpact") } else { layout(func) } {
            Ok(l) => l,
            Err(missing) => {
                eprintln!("livemods: hitreg: no {missing} in OnImpact's reflection; off");
                st.tries = u32::MAX;
                return;
            }
        };
        match rpc::wrap("ShooterProjectile", "OnImpact", "HITREG_OnImpact", w_on_impact, &ORIG_ON_IMPACT) {
            Wrapped::NoClass => {}
            Wrapped::Failed(why) => {
                eprintln!("livemods: hitreg: {why}; off");
                st.tries = u32::MAX;
            }
            Wrapped::Ok => {
                eprintln!("livemods: hitreg on: players' own arrow hits are judged here ({l:?})");
                st.layout = Some(l);
                st.installed = true;
            }
        }
    }

    fn location(actor: usize) -> Option<([f32; 3], f32)> {
        let root = reflect::get::<usize>(actor, "RootComponent").filter(|&r| r != 0)?;
        let at = reflect::get::<[f32; 3]>(root, "RelativeLocation")?;
        let rot = reflect::get::<[f32; 3]>(root, "RelativeRotation")?;
        Some((at, rot[1]))
    }

    extern "C" fn w_on_impact(this: usize, stack: usize, result: usize) {
        let l = STATE.with(|s| s.borrow().layout);
        let applying = APPLYING.with(|a| a.get());
        let hit = match l {
            Some(l) if !applying && stack != 0 && unsafe { *((stack + FRAME_NODE) as *const usize) } == l.func => {
                let locals = unsafe { *((stack + FRAME_LOCALS) as *const usize) };
                (locals != 0).then_some((l, locals + l.hit))
            }
            _ => None,
        };
        // Only an arrow or bolt a player shot can carry a claim (not a grenade or a turret's).
        let pawn = match hit {
            Some(_) if reflect::is_a(this, "PrimalProjectileArrow") => reflect::get::<usize>(this, "Instigator").unwrap_or(0),
            _ => 0,
        };
        let Some((l, hit)) = hit.filter(|_| pawn != 0 && reflect::is_a(pawn, "ShooterCharacter")) else {
            rpc::call_orig(&ORIG_ON_IMPACT, this, stack, result);
            return;
        };
        let actor = reflect::weak_get(unsafe { &*((hit + l.actor) as *const WeakPtr) });
        // Held only when called from native code (`ProcessEvent`): a script caller's bytecode
        // must be stepped past the parameters by the thunk itself.
        let from_native = unsafe { *((stack + FRAME_CODE) as *const usize) } == 0;
        let pc = reflect::get::<usize>(pawn, "Controller").unwrap_or(0);
        let hold = from_native
            && unsafe { *((hit + l.from_rep.0 - l.hit) as *const u8) } & l.from_rep.1 == 0
            && STATE.with(|s| s.borrow().claimers.contains(&pc))
            && is_wild_alive(actor);
        let held = hold.then(|| unsafe { std::slice::from_raw_parts((hit - l.hit) as *const u8, l.from_rep.0 + 1) }.to_vec());
        if !hold {
            rpc::call_orig(&ORIG_ON_IMPACT, this, stack, result);
        }
        let point = unsafe { *((hit + l.impact_point) as *const [f32; 3]) };
        let mut arrow = WeakPtr { object_index: 0, serial_number: 0 };
        let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_ASSIGN) };
        assign(&mut arrow, this);
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            let used = st.taken.contains(&arrow);
            st.landings.push_back(ServerLanding {
                at: Instant::now(),
                pawn,
                arrow,
                actor,
                point,
                on_character: actor != 0 && reflect::is_a(actor, "PrimalCharacter"),
                used,
                held,
            });
        });
    }

    fn is_wild_alive(actor: usize) -> bool {
        actor != 0
            && reflect::is_a(actor, "PrimalDinoCharacter")
            && reflect::get::<i32>(actor, "TargetingTeam").is_some_and(|t| t < WILD_TEAM_MAX)
            && reflect::get_bool(actor, "bIsDead") != Some(true)
    }

    /// A DLL player's `arkmods hit ...`.
    pub fn client_command(p: Player, text: &str) {
        let Some(claim) = parse(text) else { return };
        let pawn = reflect::get::<usize>(p.pc, "Pawn").unwrap_or(0);
        if pawn == 0 {
            return;
        }
        let by = players::name(p);
        let mut extra = String::new();
        let gap = match find_target(&claim) {
            Ok((t, at, yaw)) => {
                let srv = bone_world(t, &claim.bone).map(|w| to_local(at, yaw, w));
                let v = reflect::get::<usize>(t, "CharacterMovement").filter(|&m| m != 0).and_then(|m| reflect::get::<[f32; 3]>(m, "Velocity"));
                // The creature's speed and how often it is sent: the bone gap grows with both,
                // since the client draws a moving creature behind where the server has it.
                extra = format!(
                    ",\"speed\":{:.0},\"net_hz\":{:.1}",
                    v.map_or(-1.0, |v| (v[0] * v[0] + v[1] * v[1]).sqrt()),
                    reflect::get::<f32>(t, "NetUpdateFrequency").unwrap_or(-1.0)
                );
                // The pose gap in two parts: where the mesh sits on the capsule (the client's
                // easing), and the bone relative to the mesh (the animation itself), plus
                // whether the server's skeletal mesh tick is actually enabled.
                let mesh = reflect::get::<usize>(t, "Mesh").filter(|&m| m != 0);
                let srv_mesh = mesh.and_then(|m| reflect::get::<[f32; 3]>(m, "RelativeLocation"));
                if let Some(m) = mesh {
                    if let Some(f) = reflect::get::<u8>(m, "MeshComponentUpdateFlag") {
                        extra += &format!(",\"mesh_flag\":{f}");
                    }
                    let tf = unsafe { crate::netrate::read_tick_flags(m) };
                    let tick_en = (tf & crate::netrate::TICK_BIT_ENABLED) != 0;
                    extra += &format!(",\"mesh_tick\":{tick_en}");
                }
                if let (Some(cm), Some(sm)) = (claim.mesh_local, srv_mesh) {
                    extra += &format!(",\"mesh_cm\":{:.0}", dist(cm, sm));
                    if let (Some(cb), Some(sb)) = (claim.bone_local, srv) {
                        let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
                        extra += &format!(",\"anim_cm\":{:.0}", dist(sub(cb, cm), sub(sb, sm)));
                    }
                }
                (Some(dist(at, claim.seen_at)), claim.bone_local.zip(srv).map(|(seen, now)| dist(seen, now)))
            }
            Err(_) => (None, None),
        };
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if !st.installed {
                return;
            }
            st.claimers.insert(p.pc);
            // A bow shoots about once a second; more waiting claims than this are not arrows.
            if st.claims.iter().filter(|c| c.pawn == pawn).count() >= 8 {
                *st.counts.entry("rate_limited").or_default() += 1;
                return;
            }
            st.claims.push_back(Pending { at: Instant::now(), pawn, claim, by, gap, extra });
        });
    }

    /// What a claim was paired with.
    struct Paired {
        arrow: WeakPtr,
        /// What it struck (0 when still flying).
        actor: usize,
        /// Where it landed, or where it is.
        point: [f32; 3],
        on_character: bool,
        in_flight: bool,
        held: Option<Vec<u8>>,
    }

    /// Decides every claim whose server arrow is known (or that waited long enough).
    fn settle() {
        let decided: Vec<(Pending, Option<Paired>)> = STATE.with(|s| {
            let mut st = s.borrow_mut();
            let now = Instant::now();
            let mut out = Vec::new();
            let mut keep = VecDeque::new();
            while let Some(c) = st.claims.pop_front() {
                let age = now.duration_since(c.at).as_secs_f32();
                let near = |l: &ServerLanding| !l.used && l.pawn == c.pawn && (l.at.max(c.at) - l.at.min(c.at)).as_secs_f32() <= PAIR_WINDOW_S;
                let pick = st
                    .landings
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| near(l))
                    .min_by(|a, b| {
                        let d = |l: &ServerLanding| (l.at.max(c.at) - l.at.min(c.at)).as_secs_f32();
                        // A landing on a character first (it may be on this creature), then the closest in time.
                        (!a.1.on_character, d(a.1)).partial_cmp(&(!b.1.on_character, d(b.1))).unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .map(|(i, l)| (i, l.on_character));
                match pick {
                    Some((i, on_char)) if on_char || age >= SETTLE_S => {
                        let l = &mut st.landings[i];
                        l.used = true;
                        let p = Paired { arrow: l.arrow, actor: l.actor, point: l.point, on_character: l.on_character, in_flight: false, held: l.held.take() };
                        out.push((c, Some(p)));
                    }
                    None if age >= PAIR_WINDOW_S => out.push((c, None)),
                    _ => keep.push_back(c),
                }
            }
            st.claims = keep;
            out
        });
        for (c, i) in decided {
            decide(c, i);
        }
        // Held hits no claim took in time are dealt as the server flew them.
        let unclaimed: Vec<(WeakPtr, Vec<u8>)> = STATE.with(|s| {
            let mut st = s.borrow_mut();
            let now = Instant::now();
            let mut out = Vec::new();
            for l in st.landings.iter_mut() {
                if now.duration_since(l.at).as_secs_f32() > PAIR_WINDOW_S
                    && let Some(h) = l.held.take()
                {
                    out.push((l.arrow, h));
                }
            }
            while st.landings.front().is_some_and(|l| now.duration_since(l.at).as_secs_f32() > PAIR_WINDOW_S * 2.0) {
                st.landings.pop_front();
            }
            while st.landings.len() > 256 {
                if let Some(l) = st.landings.pop_front()
                    && let Some(h) = l.held
                {
                    out.push((l.arrow, h));
                }
            }
            out
        });
        let n = unclaimed.len() as u64;
        for (arrow, h) in unclaimed {
            release(arrow, &h);
        }
        if n > 0 {
            STATE.with(|s| *s.borrow_mut().counts.entry("held_unclaimed").or_default() += n);
        }
    }

    /// Calls `f` with every actor in the world's levels.
    fn each_actor(mut f: impl FnMut(usize)) {
        let world = reflect::game_world();
        if world == 0 {
            return;
        }
        let levels = unsafe { *((world + WORLD_LEVELS) as *const *const usize) };
        let nlev = unsafe { *((world + WORLD_LEVELS + 8) as *const i32) }.max(0) as usize;
        for li in 0..nlev {
            let level = unsafe { *levels.add(li) };
            if level == 0 {
                continue;
            }
            let actors = unsafe { *((level + LEVEL_ACTORS) as *const *const usize) };
            let n = unsafe { *((level + LEVEL_ACTORS + 8) as *const i32) }.max(0) as usize;
            for i in 0..n {
                let a = unsafe { *actors.add(i) };
                if a != 0 {
                    f(a);
                }
            }
        }
    }

    /// The wild creature of `class` nearest to where the client saw it, if alive.
    fn find_target(claim: &Claim) -> Result<(usize, [f32; 3], f32), Verdict> {
        let want = std::ffi::CString::new(claim.class.as_str()).map_err(|_| Verdict::NoTarget)?;
        let init: extern "C" fn(*mut [i32; 2], *const std::ffi::c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
        let mut name = [0i32; 2];
        // FNAME_Find: a class nobody loaded has no name yet.
        init(&mut name, want.as_ptr(), 0, 1);
        if name[0] <= 0 {
            return Err(Verdict::NoTarget);
        }
        let mut best: Option<(usize, [f32; 3], f32, f32)> = None;
        each_actor(|a| {
            let cls = unsafe { *((a + OBJ_CLASS) as *const usize) };
            if cls == 0 || unsafe { *((cls + OBJ_NAME) as *const [i32; 2]) } != name {
                return;
            }
            let Some((at, yaw)) = location(a) else { return };
            let d = dist(at, claim.seen_at);
            if d <= LAG_ALLOWANCE_CM && best.is_none_or(|b| d < b.3) {
                best = Some((a, at, yaw, d));
            }
        });
        let (a, at, yaw, _) = best.ok_or(Verdict::NoTarget)?;
        if !reflect::get::<i32>(a, "TargetingTeam").is_some_and(|t| t < WILD_TEAM_MAX) {
            return Err(Verdict::NoTarget);
        }
        if reflect::get_bool(a, "bIsDead") == Some(true) {
            return Err(Verdict::Dead);
        }
        Ok((a, at, yaw))
    }

    /// The player's oldest arrow still flying that no claim took yet.
    fn in_flight_arrow(pawn: usize) -> Option<(WeakPtr, [f32; 3])> {
        let taken = STATE.with(|s| s.borrow().taken.clone());
        let mut best: Option<(usize, f64)> = None;
        each_actor(|a| {
            if !reflect::is_a(a, "PrimalProjectileArrow")
                || reflect::get::<usize>(a, "Instigator") != Some(pawn)
                || reflect::get_bool(a, "bHasImpacted") != Some(false)
            {
                return;
            }
            let born = reflect::get::<f64>(a, "CreationTime").unwrap_or(f64::MAX);
            if best.is_none_or(|b| born < b.1) {
                let mut w = WeakPtr { object_index: 0, serial_number: 0 };
                let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_ASSIGN) };
                assign(&mut w, a);
                if !taken.contains(&w) {
                    best = Some((a, born));
                }
            }
        });
        let (a, _) = best?;
        let mut w = WeakPtr { object_index: 0, serial_number: 0 };
        let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_ASSIGN) };
        assign(&mut w, a);
        let at = location(a)?.0;
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.taken.push_back(w);
            if st.taken.len() > 64 {
                st.taken.pop_front();
            }
        });
        Some((w, at))
    }

    fn decide(mut c: Pending, picked: Option<Paired>) {
        let t0 = Instant::now();
        let target = find_target(&c.claim);
        let shooter = location(c.pawn).map(|l| l.0).unwrap_or([0.0; 3]);
        let mut point = [0.0; 3];
        let mut picked = match (&target, picked) {
            (Ok(_), None) => in_flight_arrow(c.pawn).map(|(arrow, at)| Paired { arrow, actor: 0, point: at, on_character: false, in_flight: true, held: None }),
            (_, p) => p,
        };
        let held = picked.as_mut().and_then(|p| p.held.take().map(|h| (p.arrow, h)));
        let verdict = match (target, &picked) {
            (Err(v), _) => v,
            (Ok(_), None) => Verdict::NoServerArrow,
            (Ok((t, at, yaw)), Some(p)) => {
                point = to_world(at, yaw, c.claim.local);
                if p.actor != 0 && p.actor != t {
                    c.extra += &format!(
                        ",\"struck\":\"{}\",\"struck_self\":{},\"struck_from_target_cm\":{:.0}",
                        reflect::class_name(p.actor),
                        p.actor == c.pawn,
                        dist(p.point, at)
                    );
                }
                let landing = Landing {
                    point: p.point,
                    on_target: p.actor == t,
                    on_other_character: p.on_character && p.actor != t,
                    in_flight: p.in_flight,
                    held: held.is_some(),
                };
                let v = judge(shooter, point, landing);
                match (v, &held) {
                    (_, Some(_)) if held_hit(v) == HeldHit::GoesToClaimed => {
                        if apply(p.arrow, t, point, shooter, &c.claim.bone) { Verdict::Redirected } else { Verdict::NoServerArrow }
                    }
                    (Verdict::Apply, None) if !apply(p.arrow, t, point, shooter, &c.claim.bone) => Verdict::NoServerArrow,
                    _ => v,
                }
            }
        };
        if verdict != Verdict::Redirected
            && let Some((arrow, h)) = held
        {
            release(arrow, &h);
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        record(&c, verdict, point, shooter, ms);
    }

    /// The most derived `OnImpact` (a blueprint may override the native one).
    fn on_impact_func(a: usize) -> usize {
        let mut cls = unsafe { *((a + OBJ_CLASS) as *const usize) };
        for _ in 0..32 {
            if cls == 0 {
                break;
            }
            let func = rpc::find_function(cls, "OnImpact");
            if func != 0 {
                return func;
            }
            cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
        }
        0
    }

    fn process_on_impact(a: usize, func: usize, params: usize) {
        let vt = unsafe { *(a as *const *const usize) };
        let process: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT)) };
        APPLYING.with(|f| f.set(true));
        process(a, func, params);
        APPLYING.with(|f| f.set(false));
    }

    /// Deals a held hit as the server flew it.
    fn release(arrow: WeakPtr, held: &[u8]) {
        let a = reflect::weak_get(&arrow);
        let func = if a != 0 { on_impact_func(a) } else { 0 };
        if func == 0 {
            return;
        }
        // u64s: the hit's vectors and pointers are read in place.
        let mut params = vec![0u64; 0x80];
        unsafe { std::ptr::copy_nonoverlapping(held.as_ptr(), params.as_mut_ptr() as *mut u8, held.len().min(0x400)) };
        process_on_impact(a, func, params.as_mut_ptr() as usize);
    }

    pub fn location_yaw(actor: usize) -> Option<([f32; 3], f32)> {
        location(actor)
    }

    /// A bone's world position in the server's pose of `creature`
    /// (`USceneComponent::GetSocketLocation`, which takes bone names on a skeletal mesh).
    pub fn bone_world(creature: usize, bone: &str) -> Option<[f32; 3]> {
        let mesh = reflect::get::<usize>(creature, "Mesh").filter(|&m| m != 0)?;
        let name = std::ffi::CString::new(bone).ok().filter(|_| bone != "None")?;
        let mut func = 0;
        let mut cls = unsafe { *((mesh + OBJ_CLASS) as *const usize) };
        for _ in 0..32 {
            if cls == 0 || func != 0 {
                break;
            }
            func = rpc::find_function(cls, "GetSocketLocation");
            cls = unsafe { *((cls + STRUCT_SUPER) as *const usize) };
        }
        if func == 0 {
            return None;
        }
        let (arg, ret) = (property(func, "InSocketName"), property(func, "ReturnValue"));
        if arg == 0 || ret == 0 {
            return None;
        }
        // u64s: the return vector is read in place, and a byte array may sit at an odd address.
        let mut params = [0u64; 8];
        let base = params.as_mut_ptr() as usize;
        let off = |p: usize| unsafe { *((p + PROP_OFFSET) as *const i32) } as usize;
        let init: extern "C" fn(*mut [i32; 2], *const std::ffi::c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
        init((base + off(arg)) as *mut [i32; 2], name.as_ptr(), 0, 1);
        let vt = unsafe { *(mesh as *const *const usize) };
        let process: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT)) };
        process(mesh, func, base);
        Some(unsafe { *((base + off(ret)) as *const [f32; 3]) })
    }

    /// Hands the server's arrow a hit on `target` at `point` through `OnImpact`.
    fn apply(arrow: WeakPtr, target: usize, point: [f32; 3], shooter: [f32; 3], bone: &str) -> bool {
        let Some(l) = STATE.with(|s| s.borrow().layout) else { return false };
        let a = reflect::weak_get(&arrow);
        let mesh = reflect::get::<usize>(target, "Mesh").unwrap_or(0);
        if a == 0 || mesh == 0 {
            return false;
        }
        let func = on_impact_func(a);
        if func == 0 {
            return false;
        }
        let d = [point[0] - shooter[0], point[1] - shooter[1], point[2] - shooter[2]];
        let n = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt().max(1.0);
        let dir = [d[0] / n, d[1] / n, d[2] / n];
        let back = [-dir[0], -dir[1], -dir[2]];
        let _ = players::call_on(a, &format!("K2_SetActorLocation (X={:.1},Y={:.1},Z={:.1}) false", point[0], point[1], point[2]));
        let mut params = vec![0u64; 0x80];
        let base = params.as_mut_ptr() as usize;
        let hit = base + l.hit;
        let put = |off: usize, v: [f32; 3]| unsafe { *((hit + off) as *mut [f32; 3]) = v };
        unsafe {
            *((hit + l.blocking.0) as *mut u8) |= l.blocking.1;
            *((hit + l.time) as *mut f32) = 0.5;
        }
        put(l.location, point);
        put(l.impact_point, point);
        put(l.normal, back);
        put(l.impact_normal, back);
        put(l.trace_start, [point[0] - dir[0] * 100.0, point[1] - dir[1] * 100.0, point[2] - dir[2] * 100.0]);
        put(l.trace_end, [point[0] + dir[0] * 100.0, point[1] + dir[1] * 100.0, point[2] + dir[2] * 100.0]);
        let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_ASSIGN) };
        assign((hit + l.actor) as *mut WeakPtr, target);
        assign((hit + l.component) as *mut WeakPtr, mesh);
        if bone != "None"
            && let Ok(b) = std::ffi::CString::new(bone)
        {
            let init: extern "C" fn(*mut [i32; 2], *const std::ffi::c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
            init((hit + l.bone) as *mut [i32; 2], b.as_ptr(), 0, 1);
        }
        let _ = l.from_rep;
        // The arrow already landed where the server flew it, and an arrow deals its damage
        // only on its first impact (`OnImpact` returns early once `bHasImpacted`, and
        // `Explode` once `bExploded`); this impact replaces that one.
        for flag in ["bHasImpacted", "bExploded"] {
            if let Some((off, mask)) = reflect::bool_spec(a, flag) {
                unsafe { *((a + off) as *mut u8) &= !mask };
            }
        }
        process_on_impact(a, func, base);
        true
    }

    fn record(c: &Pending, v: Verdict, point: [f32; 3], shooter: [f32; 3], ms: f64) {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            *st.counts.entry(v.key()).or_default() += 1;
            let Some(dir) = st.dir.clone() else { return };
            let summary = format!(
                "{{{}}}\n",
                st.counts.iter().map(|(k, n)| format!("\"{k}\":{n}")).collect::<Vec<_>>().join(",")
            );
            let _ = std::fs::write(dir.join("hitreg.json"), summary);
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            let line = format!(
                "{{\"t\":{unix:.3},\"by\":\"{}\",\"verdict\":\"{}\",\"class\":\"{}\",\"bone\":\"{}\",\"range_cm\":{:.0},\"moved_cm\":{},\"pose_cm\":{}{},\"ms\":{ms:.2}}}\n",
                crate::pings::clean(&c.by),
                v.key(),
                c.claim.class,
                c.claim.bone,
                if point == [0.0; 3] { 0.0 } else { dist(shooter, point) },
                c.gap.0.map_or("null".into(), |g| format!("{g:.0}")),
                c.gap.1.map_or("null".into(), |g| format!("{g:.0}")),
                c.extra,
            );
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("hitreg.jsonl")) {
                let _ = f.write_all(line.as_bytes());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_claim_and_refuses_junk() {
        let c = parse("arkmods hit Raptor_Character_BP_C 100 -200 30.5 40 0 12 Cnt_Head_JNT_SKL").unwrap();
        assert_eq!(c.class, "Raptor_Character_BP_C");
        assert_eq!(c.seen_at, [100.0, -200.0, 30.5]);
        assert_eq!(c.bone, "Cnt_Head_JNT_SKL");
        assert!(parse("arkmods hit Raptor 1 2 3 4 5 6").is_none());
        assert!(parse("arkmods hit Rap\"tor 1 2 3 4 5 6 None").is_none());
        assert!(parse("arkmods hit Raptor 1 2 NaN 4 5 6 None").is_none());
    }

    #[test]
    fn a_claim_may_carry_where_its_bone_was() {
        let c = parse("arkmods hit Raptor_Character_BP_C 100 -200 30 40 0 12 Cnt_Head_JNT_SKL 80 -5 60").unwrap();
        assert_eq!(c.bone_local, Some([80.0, -5.0, 60.0]));
        assert!(parse("arkmods hit Raptor_Character_BP_C 100 -200 30 40 0 12 Cnt_Head_JNT_SKL 80 -5").is_none());
        let c = parse("arkmods hit Raptor_Character_BP_C 100 -200 30 40 0 12 Cnt_Head_JNT_SKL 80 -5 60 -30 0 -88").unwrap();
        assert_eq!(c.mesh_local, Some([-30.0, 0.0, -88.0]));
    }

    #[test]
    fn to_local_undoes_to_world() {
        let at = [500.0, -300.0, 20.0];
        let w = to_world(at, 37.0, [120.0, -40.0, 55.0]);
        let l = to_local(at, 37.0, w);
        assert!((l[0] - 120.0).abs() < 1e-3 && (l[1] + 40.0).abs() < 1e-3 && (l[2] - 55.0).abs() < 1e-3);
    }

    #[test]
    fn local_point_turns_with_the_creature() {
        // A creature at (100, 0, 0) facing +Y: 50 cm ahead of it is (100, 50, 0).
        let p = to_world([100.0, 0.0, 0.0], 90.0, [50.0, 0.0, 0.0]);
        assert!((p[0] - 100.0).abs() < 1e-3 && (p[1] - 50.0).abs() < 1e-3);
    }

    fn land(point: [f32; 3]) -> Landing {
        Landing { point, on_target: false, on_other_character: false, in_flight: false, held: false }
    }

    #[test]
    fn a_server_arrow_still_flying_short_of_the_creature_is_not_blocked() {
        let mut l = land([1500.0, 0.0, 0.0]);
        l.in_flight = true;
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], l), Verdict::Apply);
    }

    #[test]
    fn a_server_arrow_that_flew_past_lets_the_hit_count() {
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], land([3600.0, 200.0, -100.0])), Verdict::Apply);
    }

    #[test]
    fn a_server_arrow_that_landed_short_was_blocked() {
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], land([1500.0, 0.0, 0.0])), Verdict::Blocked);
    }

    #[test]
    fn the_servers_own_hit_and_other_targets_are_never_doubled() {
        let mut l = land([3000.0, 0.0, 0.0]);
        l.on_target = true;
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], l), Verdict::ServerCounted);
        let mut l = land([1000.0, 0.0, 0.0]);
        l.on_other_character = true;
        assert_eq!(judge([0.0; 3], [3000.0, 0.0, 0.0], l), Verdict::OtherCharacter);
    }

    #[test]
    fn a_held_hit_on_a_packmate_goes_to_the_creature_the_player_saw() {
        // The server's arrow struck a packmate 2 m in front of the Raptor the player hit.
        let mut l = land([1000.0, 0.0, 0.0]);
        l.on_other_character = true;
        l.held = true;
        let v = judge([0.0; 3], [1200.0, 0.0, 0.0], l);
        assert_eq!(v, Verdict::Apply);
        assert_eq!(held_hit(v), HeldHit::GoesToClaimed);
    }

    #[test]
    fn a_held_hit_stands_when_the_claim_fails_or_the_server_hit_the_same_creature() {
        let mut l = land([21_000.0, 0.0, 0.0]);
        l.on_other_character = true;
        l.held = true;
        assert_eq!(held_hit(judge([0.0; 3], [20_000.0, 0.0, 0.0], l)), HeldHit::Stands);
        let mut l = land([1200.0, 0.0, 0.0]);
        l.on_target = true;
        l.held = true;
        assert_eq!(held_hit(judge([0.0; 3], [1200.0, 0.0, 0.0], l)), HeldHit::Stands);
        for v in [Verdict::NoTarget, Verdict::Dead, Verdict::NoServerArrow, Verdict::Blocked] {
            assert_eq!(held_hit(v), HeldHit::Stands);
        }
    }

    #[test]
    fn out_of_bow_range_is_refused() {
        assert_eq!(judge([0.0; 3], [20_000.0, 0.0, 0.0], land([21_000.0, 0.0, 0.0])), Verdict::TooFar);
    }
}
