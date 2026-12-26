//! Server-authoritative arrow hit registration: wraps `OnImpact`, holds wild hits, and settles claims.
#[cfg(target_os = "linux")]
mod apply;
mod judge;

pub use judge::{
    ApplyOutcome, ArrowDamageSnap, Claim, HELD_RELEASE_S, HeldHit, IN_FLIGHT_SETTLE_S, KEEP_ALIVE_MIN_S, KeptArrow,
    LAG_ALLOWANCE_CM, Landing, MAX_RANGE_CM, PAIR_WINDOW_S, PRE_CLAIM_GROUND_WINDOW_S, PRE_CLAIM_INSTANT_S,
    SETTLE_S, SHORT_ALLOWANCE_CM, Verdict, after_kept_impact, choose_apply_path, clamp_keep_alive, held_hit,
    is_pairable_landing, judge, parse, resolve_applied_verdict, should_release_held, should_settle_in_flight,
    should_settle_landing, to_local, to_world, unpaired_verdict,
};

#[cfg(target_os = "linux")]
pub use live::{HitregTelemetry, client_command, settle_if_waiting, telemetry_snapshot, tick};
#[cfg(target_os = "linux")]
pub(crate) use live::probe_apply_in_flight;

#[cfg(target_os = "linux")]
mod live {
    use super::apply::{
        APPLYING, Layout, apply_hit, build_layout, keep_arrow_alive, limit_pickup, prologues_match, release_held,
        snapshot_arrow_damage, write_record,
    };
    use super::judge::{
        ApplyOutcome, ArrowDamageSnap, Claim, HeldHit, IN_FLIGHT_SETTLE_S, LAG_ALLOWANCE_CM, Landing, MAX_RANGE_CM,
        PAIR_WINDOW_S, PRE_CLAIM_INSTANT_S, SETTLE_S, Verdict, dist, held_hit, is_pairable_landing, judge, parse,
        resolve_applied_verdict, should_release_held, should_settle_in_flight, should_settle_landing, to_local,
        to_world, unpaired_verdict,
    };
    use crate::players::{self, Player};
    use crate::rpc::{self, RetryInstall, Wrapped};
    use ark_server_abi::offsets::{
        FNAME_INIT_ANSI, FRAME_CODE, FRAME_LOCALS, FRAME_NODE, OBJ_CLASS, OBJ_NAME, PROCESS_EVENT,
        SLOT_PROCESS_EVENT, TICK_BIT_ENABLED, WEAK_PTR_ASSIGN, WILD_TEAM_MAX, read_tick_flags,
    };
    use ark_server_abi::reflect;
    use ark_server_abi::ue::{WeakPtr, weak_get};
    use ark_server_abi::world::{
        actor_location_yaw, bone_world, find_function, find_shooter_class, for_each_actor, for_each_actor_while,
        game_world,
    };
    use std::cell::RefCell;
    use std::collections::{BTreeMap, VecDeque};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    static ORIG_ON_IMPACT: AtomicUsize = AtomicUsize::new(0);

    struct ServerLanding {
        at: Instant,
        pawn: usize,
        arrow: WeakPtr,
        actor: usize,
        point: [f32; 3],
        on_character: bool,
        used: bool,
        held: Option<Vec<u8>>,
        snap: Option<ArrowDamageSnap>,
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub struct HitregTelemetry {
        pub shots_judged: u64,
        pub client_assisted_hits: u64,
        pub server_counted_hits: u64,
        pub redirected_hits: u64,
        pub instant_settles: u64,
        pub multi_arrow_waits: u64,
        pub broken_arrow_fallbacks: u64,
        pub rejected_hits: u64,
    }

    struct Pending {
        at: Instant,
        pawn: usize,
        claim: Claim,
        by: String,
        gap: (Option<f32>, Option<f32>),
        extra: String,
        waited: bool,
    }

    struct State {
        dir: Option<PathBuf>,
        layout: Option<Layout>,
        landings: VecDeque<ServerLanding>,
        claims: VecDeque<Pending>,
        counts: BTreeMap<&'static str, u64>,
        instant_settles: u64,
        multi_arrow_waits: u64,
        broken_arrow_fallbacks: u64,
        taken: VecDeque<WeakPtr>,
        claimers: std::collections::HashSet<usize>,
        install: RetryInstall,
        aborted: bool,
    }

    impl Default for State {
        fn default() -> Self {
            Self {
                dir: None,
                layout: None,
                landings: VecDeque::new(),
                claims: VecDeque::new(),
                counts: BTreeMap::new(),
                instant_settles: 0,
                multi_arrow_waits: 0,
                broken_arrow_fallbacks: 0,
                taken: VecDeque::new(),
                claimers: std::collections::HashSet::new(),
                install: RetryInstall::new(),
                aborted: false,
            }
        }
    }

    /// O(1) snapshot of hitreg counters for live server telemetry.
    pub fn telemetry_snapshot() -> HitregTelemetry {
        STATE.with(|s| {
            let Ok(st) = s.try_borrow() else {
                return HitregTelemetry::default();
            };
            let get = |k: &'static str| st.counts.get(k).copied().unwrap_or(0);
            let applied = get("applied");
            let redirected = get("redirected");
            let server_counted = get("server_counted");
            let rejected = get("no_target")
                + get("dead")
                + get("too_far")
                + get("other_character")
                + get("blocked")
                + get("no_server_arrow");
            HitregTelemetry {
                shots_judged: applied + redirected + server_counted + rejected,
                client_assisted_hits: applied + redirected,
                server_counted_hits: server_counted,
                redirected_hits: redirected,
                instant_settles: st.instant_settles,
                multi_arrow_waits: st.multi_arrow_waits,
                broken_arrow_fallbacks: st.broken_arrow_fallbacks,
                rejected_hits: rejected,
            }
        })
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    pub fn tick(dir: &Path) {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if st.dir.is_none() {
                st.dir = Some(dir.to_path_buf());
            }
            if !st.aborted && !st.install.done {
                let mut aborted = false;
                let mut layout_out = None;
                st.install.try_step(|| {
                    if !prologues_match() {
                        eprintln!("livemods: hitreg: a function's prologue differs in this build; off");
                        aborted = true;
                        return false;
                    }
                    let class = find_shooter_class("ShooterProjectile");
                    if class == 0 {
                        return false;
                    }
                    let vt = unsafe { *(class as *const *const usize) };
                    if unsafe { *vt.add(SLOT_PROCESS_EVENT) } != PROCESS_EVENT {
                        eprintln!("livemods: hitreg: ProcessEvent isn't slot {SLOT_PROCESS_EVENT}; off");
                        aborted = true;
                        return false;
                    }
                    let func = find_function(class, "OnImpact");
                    let l = match if func == 0 { Err("OnImpact") } else { build_layout(class, func) } {
                        Ok(l) => l,
                        Err(missing) => {
                            eprintln!("livemods: hitreg: no {missing} in OnImpact's reflection; off");
                            aborted = true;
                            return false;
                        }
                    };
                    match rpc::wrap("ShooterProjectile", "OnImpact", "HITREG_OnImpact", w_on_impact, &ORIG_ON_IMPACT) {
                        Wrapped::NoClass => false,
                        Wrapped::Failed(why) => {
                            eprintln!("livemods: hitreg: {why}; off");
                            aborted = true;
                            false
                        }
                        Wrapped::Ok => {
                            eprintln!("livemods: hitreg on: players' own arrow hits are judged here ({l:?})");
                            layout_out = Some(l);
                            true
                        }
                    }
                });
                if aborted {
                    st.aborted = true;
                }
                if let Some(l) = layout_out {
                    st.layout = Some(l);
                }
            }
        });
    }

    pub fn settle_if_waiting() {
        if STATE.with(|s| s.try_borrow().is_ok_and(|st| !st.claims.is_empty() || !st.landings.is_empty())) {
            settle();
        }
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
        let pawn = match hit {
            Some(_) if reflect::is_a(this, "PrimalProjectileArrow") => reflect::get::<usize>(this, "Instigator").unwrap_or(0),
            _ => 0,
        };
        let Some((l, hit)) = hit.filter(|_| pawn != 0 && reflect::is_a(pawn, "ShooterCharacter")) else {
            rpc::call_orig(&ORIG_ON_IMPACT, this, stack, result);
            return;
        };
        let actor = weak_get(unsafe { &*((hit + l.actor) as *const WeakPtr) });
        let on_character = actor != 0 && reflect::is_a(actor, "PrimalCharacter");
        let from_native = unsafe { *((stack + FRAME_CODE) as *const usize) } == 0;
        let pc = reflect::get::<usize>(pawn, "Controller").unwrap_or(0);
        let is_claimer = STATE.with(|s| s.borrow().claimers.contains(&pc));
        let hold = from_native
            && unsafe { *((hit + l.from_rep.0 - l.hit) as *const u8) } & l.from_rep.1 == 0
            && is_claimer
            && is_wild_alive(actor);
        let snap = snapshot_arrow_damage(l, this, pawn);
        let held = hold.then(|| unsafe { std::slice::from_raw_parts((hit - l.hit) as *const u8, l.from_rep.0 + 1) }.to_vec());
        if !hold {
            let kept = (!on_character).then(|| keep_arrow_alive(l, this));
            rpc::call_orig(&ORIG_ON_IMPACT, this, stack, result);
            if let Some(before) = kept {
                limit_pickup(l, this, before);
            }
        }
        let point = unsafe { *((hit + l.impact_point) as *const [f32; 3]) };
        let arrow = weak_of(this);
        let should_settle = STATE.with(|s| {
            let mut st = s.borrow_mut();
            let used = st.taken.contains(&arrow);
            st.landings.push_back(ServerLanding {
                at: Instant::now(),
                pawn,
                arrow,
                actor,
                point,
                on_character,
                used,
                held,
                snap,
            });
            !st.claims.is_empty()
        });
        if should_settle {
            settle();
        }
    }

    /// `TWeakObjectPtr` to `obj` through the engine's own assign.
    fn weak_of(obj: usize) -> WeakPtr {
        let mut w = WeakPtr { object_index: 0, serial_number: 0 };
        let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_PTR_ASSIGN) };
        assign(&mut w, obj);
        w
    }

    /// Testmap probe: the exact in-flight branch of `decide` (snapshot + `apply_hit`) for one arrow.
    pub(crate) fn probe_apply_in_flight(arrow: usize, target: usize, pawn: usize, point: [f32; 3], bone: &str) -> Option<ApplyOutcome> {
        let l = STATE.with(|s| s.borrow().layout)?;
        let shooter = actor_location_yaw(pawn).map(|l| l.0).unwrap_or([0.0; 3]);
        let w = weak_of(arrow);
        let snap = snapshot_arrow_damage(l, arrow, pawn);
        Some(apply_hit(l, w, snap, target, pawn, point, shooter, bone))
    }

    fn is_wild_alive(actor: usize) -> bool {
        actor != 0
            && reflect::is_a(actor, "PrimalDinoCharacter")
            && reflect::get::<i32>(actor, "TargetingTeam").is_some_and(|t| t < WILD_TEAM_MAX)
            && reflect::get_bool(actor, "bIsDead") != Some(true)
    }

    pub fn client_command(p: Player, text: &str) {
        let Some(claim) = parse(text) else { return };
        let pawn = reflect::get::<usize>(p.pc, "Pawn").unwrap_or(0);
        if pawn == 0 {
            return;
        }
        let boneless = claim.is_boneless();
        if boneless
            && let Some((shooter, _)) = actor_location_yaw(pawn)
            && dist(shooter, claim.seen_at) > MAX_RANGE_CM + LAG_ALLOWANCE_CM
        {
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                if st.install.done {
                    *st.counts.entry(Verdict::IgnoredNonArrow.key()).or_default() += 1;
                }
            });
            return;
        }
        let by = players::name(p);
        let mut extra = String::new();
        let gap = if boneless {
            (None, None)
        } else {
            match find_target(&claim) {
                Ok((t, at, yaw)) => {
                    let srv = bone_world(t, &claim.bone).map(|w| to_local(at, yaw, w));
                    let v = reflect::get::<usize>(t, "CharacterMovement")
                        .filter(|&m| m != 0)
                        .and_then(|m| reflect::get::<[f32; 3]>(m, "Velocity"));
                    extra = format!(
                        ",\"speed\":{:.0},\"net_hz\":{:.1}",
                        v.map_or(-1.0, |v| (v[0] * v[0] + v[1] * v[1]).sqrt()),
                        reflect::get::<f32>(t, "NetUpdateFrequency").unwrap_or(-1.0)
                    );
                    let mesh = reflect::get::<usize>(t, "Mesh").filter(|&m| m != 0);
                    let srv_mesh = mesh.and_then(|m| reflect::get::<[f32; 3]>(m, "RelativeLocation"));
                    if let Some(m) = mesh {
                        if let Some(f) = reflect::get::<u8>(m, "MeshComponentUpdateFlag") {
                            extra += &format!(",\"mesh_flag\":{f}");
                        }
                        let tf = unsafe { read_tick_flags(m) };
                        let tick_en = (tf & TICK_BIT_ENABLED) != 0;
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
            }
        };
        let queued = STATE.with(|s| {
            let mut st = s.borrow_mut();
            if !st.install.done {
                return false;
            }
            if !boneless {
                st.claimers.insert(p.pc);
            }
            if st.claims.iter().filter(|c| c.pawn == pawn).count() >= 8 {
                *st.counts.entry("rate_limited").or_default() += 1;
                return false;
            }
            st.claims.push_back(Pending { at: Instant::now(), pawn, claim, by, gap, extra, waited: false });
            true
        });
        if queued {
            if !boneless {
                crate::vigil::on_hitreg_claim(p, "PrimalProjectileArrow");
            }
            settle();
        }
    }

    struct Paired {
        arrow: WeakPtr,
        actor: usize,
        point: [f32; 3],
        on_character: bool,
        in_flight: bool,
        held: Option<Vec<u8>>,
        snap: Option<ArrowDamageSnap>,
    }

    fn has_other_in_flight_arrow(pawn: usize, taken: &VecDeque<WeakPtr>) -> bool {
        let world = game_world();
        if world == 0 {
            return false;
        }
        let mut found = false;
        let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_PTR_ASSIGN) };
        for_each_actor_while(world, |a| {
            if !reflect::is_a(a, "PrimalProjectileArrow")
                || reflect::get::<usize>(a, "Instigator") != Some(pawn)
                || reflect::get_bool(a, "bHasImpacted") != Some(false)
            {
                return true;
            }
            let mut w = WeakPtr { object_index: 0, serial_number: 0 };
            assign(&mut w, a);
            if !taken.contains(&w) {
                found = true;
                return false;
            }
            true
        });
        found
    }

    fn settle() {
        let decided: Vec<(Pending, Option<Paired>)> = STATE.with(|s| {
            let mut st = s.borrow_mut();
            let now = Instant::now();
            let mut out = Vec::new();
            let mut keep = VecDeque::new();
            while let Some(mut c) = st.claims.pop_front() {
                let age = now.duration_since(c.at).as_secs_f32();
                let landing_minus_claim = |l: &ServerLanding| {
                    if l.at >= c.at {
                        l.at.duration_since(c.at).as_secs_f32()
                    } else {
                        -c.at.duration_since(l.at).as_secs_f32()
                    }
                };
                let near = |l: &ServerLanding| {
                    !l.used && l.pawn == c.pawn && is_pairable_landing(l.on_character, landing_minus_claim(l))
                };
                let pick = st
                    .landings
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| near(l))
                    .min_by(|a, b| {
                        let d = |l: &ServerLanding| landing_minus_claim(l).abs();
                        (!a.1.on_character, d(a.1))
                            .partial_cmp(&(!b.1.on_character, d(b.1)))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .map(|(i, l)| (i, l.on_character, l.at));
                match pick {
                    Some((i, on_char, l_at)) => {
                        let before_s = c.at.saturating_duration_since(l_at).as_secs_f32();
                        let wait_for_pre_claim = !on_char && age < SETTLE_S && before_s > PRE_CLAIM_INSTANT_S;
                        let multi_arrow_in_flight = if !on_char && age < SETTLE_S && !wait_for_pre_claim {
                            c.waited || has_other_in_flight_arrow(c.pawn, &st.taken)
                        } else {
                            false
                        };
                        if should_settle_landing(on_char, age, multi_arrow_in_flight, before_s) {
                            if !c.waited {
                                st.instant_settles += 1;
                            }
                            let l = &mut st.landings[i];
                            l.used = true;
                            let p = Paired {
                                arrow: l.arrow,
                                actor: l.actor,
                                point: l.point,
                                on_character: l.on_character,
                                in_flight: false,
                                held: l.held.take(),
                                snap: l.snap,
                            };
                            out.push((c, Some(p)));
                        } else {
                            if !c.waited {
                                c.waited = true;
                                if multi_arrow_in_flight {
                                    st.multi_arrow_waits += 1;
                                }
                            }
                            keep.push_back(c);
                        }
                    }
                    None if age >= PAIR_WINDOW_S
                        || (age >= IN_FLIGHT_SETTLE_S
                            && !c.claim.is_boneless()
                            && should_settle_in_flight(age, has_other_in_flight_arrow(c.pawn, &st.taken))) =>
                    {
                        out.push((c, None));
                    }
                    _ => keep.push_back(c),
                }
            }
            st.claims = keep;
            out
        });
        for (c, i) in decided {
            decide(c, i);
        }
        let unclaimed: Vec<(WeakPtr, Vec<u8>)> = STATE.with(|s| {
            let mut st = s.borrow_mut();
            let now = Instant::now();
            let mut out = Vec::new();
            for l in st.landings.iter_mut() {
                if should_release_held(now.duration_since(l.at).as_secs_f32())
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
            release_held(arrow, &h);
        }
        if n > 0 {
            STATE.with(|s| *s.borrow_mut().counts.entry("held_unclaimed").or_default() += n);
        }
    }

    fn find_target(claim: &Claim) -> Result<(usize, [f32; 3], f32), Verdict> {
        let want = std::ffi::CString::new(claim.class.as_str()).map_err(|_| Verdict::NoTarget)?;
        let init: extern "C" fn(*mut [i32; 2], *const std::ffi::c_char, i32, i32) = unsafe { std::mem::transmute(FNAME_INIT_ANSI) };
        let mut name = [0i32; 2];
        init(&mut name, want.as_ptr(), 0, 1);
        if name[0] <= 0 {
            return Err(Verdict::NoTarget);
        }
        let world = game_world();
        let mut best: Option<(usize, [f32; 3], f32, f32)> = None;
        for_each_actor(world, |a| {
            let cls = unsafe { *((a + OBJ_CLASS) as *const usize) };
            if cls == 0 || unsafe { *((cls + OBJ_NAME) as *const [i32; 2]) } != name {
                return;
            }
            let Some((at, yaw)) = actor_location_yaw(a) else { return };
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

    fn in_flight_arrow(pawn: usize) -> Option<(WeakPtr, [f32; 3])> {
        let taken = STATE.with(|s| s.borrow().taken.clone());
        let world = game_world();
        let mut best: Option<(usize, f64)> = None;
        for_each_actor(world, |a| {
            if !reflect::is_a(a, "PrimalProjectileArrow")
                || reflect::get::<usize>(a, "Instigator") != Some(pawn)
                || reflect::get_bool(a, "bHasImpacted") != Some(false)
            {
                return;
            }
            let born = reflect::get::<f64>(a, "CreationTime").unwrap_or(f64::MAX);
            if best.is_none_or(|b| born < b.1) {
                let mut w = WeakPtr { object_index: 0, serial_number: 0 };
                let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_PTR_ASSIGN) };
                assign(&mut w, a);
                if !taken.contains(&w) {
                    best = Some((a, born));
                }
            }
        });
        let (a, _) = best?;
        let mut w = WeakPtr { object_index: 0, serial_number: 0 };
        let assign: extern "C" fn(*mut WeakPtr, usize) = unsafe { std::mem::transmute(WEAK_PTR_ASSIGN) };
        assign(&mut w, a);
        let at = actor_location_yaw(a)?.0;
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
        let shooter = actor_location_yaw(c.pawn).map(|l| l.0).unwrap_or([0.0; 3]);
        let mut point = [0.0; 3];
        let layout_opt = STATE.with(|s| s.borrow().layout);
        // Fast path for boneless claims with no paired landing (e.g. client-local wild Dilo spit /
        // non-arrow AShooterProjectile): check in_flight_arrow first so we skip the 50k-actor
        // find_target walk when the player has no server arrow at all.
        let (target, mut picked) = if picked.is_none() && c.claim.is_boneless() {
            match in_flight_arrow(c.pawn) {
                Some((arrow, at)) => {
                    let snap = layout_opt.and_then(|l| snapshot_arrow_damage(l, weak_get(&arrow), c.pawn));
                    let p = Paired {
                        arrow,
                        actor: 0,
                        point: at,
                        on_character: false,
                        in_flight: true,
                        held: None,
                        snap,
                    };
                    (find_target(&c.claim), Some(p))
                }
                None => (Err(Verdict::IgnoredNonArrow), None),
            }
        } else {
            let target = find_target(&c.claim);
            let picked = match (&target, picked) {
                (Ok(_), None) => in_flight_arrow(c.pawn).map(|(arrow, at)| {
                    let snap = layout_opt.and_then(|l| snapshot_arrow_damage(l, weak_get(&arrow), c.pawn));
                    Paired {
                        arrow,
                        actor: 0,
                        point: at,
                        on_character: false,
                        in_flight: true,
                        held: None,
                        snap,
                    }
                }),
                (_, p) => p,
            };
            (target, picked)
        };
        let held = picked.as_mut().and_then(|p| p.held.take().map(|h| (p.arrow, h)));
        let mut used_fallback = false;
        let verdict = match (target, &picked) {
            (Err(v), _) => v,
            (Ok(_), None) => unpaired_verdict(&c.claim),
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
                let is_held = held.is_some();
                let needs_apply = if is_held { held_hit(v) == HeldHit::GoesToClaimed } else { v == Verdict::Apply };
                if needs_apply {
                    let outcome = layout_opt.map_or(ApplyOutcome::MissingArrow, |l| {
                        apply_hit(l, p.arrow, p.snap, t, c.pawn, point, shooter, &c.claim.bone)
                    });
                    if outcome == ApplyOutcome::Fallback {
                        used_fallback = true;
                        c.extra += ",\"applied_fallback\":true";
                    }
                    resolve_applied_verdict(v, is_held, outcome)
                } else {
                    v
                }
            }
        };
        if verdict != Verdict::Redirected
            && let Some((arrow, h)) = held
        {
            release_held(arrow, &h);
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            *st.counts.entry(verdict.key()).or_default() += 1;
            if used_fallback {
                st.broken_arrow_fallbacks += 1;
            }
            if let Some(ref dir) = st.dir {
                write_record(dir, &st.counts, &c.by, &c.claim, c.gap, &c.extra, verdict, point, shooter, ms);
            }
        });
    }
}
