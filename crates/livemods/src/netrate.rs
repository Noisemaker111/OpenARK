//! Sends what is near each player as often as the server ticks, and animates nearby
//! creatures on the dedicated server so their PhysX hit shapes match what players see.
//!
//! Why both are needed (verified from `ShooterGameServer.pdb` and Linux disassembly):
//! 1. Stock `BaseEngine.ini` caps `MaxClientRate`, `MaxInternetClientRate`, and client
//!    `ConfiguredInternetSpeed` at 15,000 B/s; `UNetConnection::InitBase` and
//!    `UWorld::NotifyControlMessage` (`NMT_Netspeed`) clamp `CurrentNetSpeed` to 60,000 B/s.
//! 2. Each character class replicates at `NetUpdateFrequency` (Raptor 7 Hz, Parasaur 9 Hz,
//!    Pawn 8 Hz), and `UNetDriver::PrepareConsideredActors` schedules
//!    `NetUpdateTime = TimeSeconds + 1/NetUpdateFrequency + U(0,1)*DeltaSeconds` (so 120 Hz
//!    still skips ~half of 120 Hz ticks; ~1000 Hz replicates nearly every tick). Moreover,
//!    `UPrimalAIStateDinoMeleeState::OnBegin`/`OnEnd` and `UpdateRunSounds` overwrite
//!    `NetUpdateFrequency` back to the class default during combat, so we re-enforce it on
//!    every 100 ms pass while a character stays near a player.
//! 3. On a dedicated server, `USkeletalMeshComponent::OnRegister` clears
//!    `bStartWithTickEnabled` and calls `SetComponentTickEnabled(false)` when
//!    `MeshComponentUpdateFlag >= 2` and `bOnlyTickWhenRenderedDontDisableOnDedicatedServer`
//!    is unset; `TickComponentInternal` / `TickPose` / `RefreshBoneTransforms` bail out on
//!    `bNeverTickOnDediServer`; `TickComponentInternal` halves/quarters ticks unless
//!    `bDedicatedForceTickingEveryFrame` is set; and `UpdateKinematicBonesToPhysics` skips
//!    PhysX hitbox updates when `bForceDisablePhysicsOnDediServer` is set or
//!    `bAlwaysForceUpdateKinematicsOnDedicatedServer` is unset. Enabling all of these ONLY
//!    for characters near a player and restoring them when they leave gives animated server
//!    hitboxes at near-zero steady-state CPU.
//!
//! `<map state>/net-rate.kv` (read only when `inotify` reports a change; zero per-tick
//! syscalls) sets:
//! - `off=1`: revert everything to stock (useful for A/B tests);
//! - `rate=<bytes/s>`: `MaxClientRate`, `MaxInternetClientRate`, and every `CurrentNetSpeed`;
//! - `near_hz=<n>` and `radius=<cm>`: characters (`APrimalCharacter`: wild dinos, tamed
//!   dinos, and players) within `radius` of any player replicate at `near_hz`, restored when
//!   they leave;
//! - `near_anim=1`: nearby characters also animate and update PhysX kinematic bones on the
//!   server, restored when they leave;
//! - `log=1`: write a 1 Hz telemetry line to `net-rate.jsonl`.

use std::collections::HashMap;

/// Default radius around each player (150 m = full bow/combat range).
pub const DEFAULT_RADIUS_CM: f32 = 15_000.0;

/// Verified Linux `USkeletalMeshComponent` bitfield masks (`ShooterGameServer` ELF + PDB):
/// - `+0x874` (Windows `+0x8b4`):
pub const BIT_ONLY_TICK_DONT_DISABLE_DEDI: u32 = 1 << 12;
pub const BIT_NEVER_TICK_DEDI: u32 = 1 << 15;
pub const BIT_FORCE_DISABLE_PHYSICS_DEDI: u32 = 1 << 17;
pub const BIT_ALWAYS_FORCE_KINEMATICS_DEDI: u32 = 1 << 22;
/// - `+0xa10` (Windows `+0xa58`):
pub const BIT_DEDI_FORCE_EVERY_FRAME: u32 = 1 << 10;
/// - `+0x39` (Linux `PrimaryComponentTick` flags u16):
pub const TICK_BIT_CAN_EVER_TICK: u16 = 1 << 1;
pub const TICK_BIT_REGISTERED: u16 = 1 << 7;
pub const TICK_BIT_ENABLED: u16 = 1 << 8;

/// The settings in `net-rate.kv`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Knobs {
    pub rate: Option<i32>,
    pub near_hz: Option<f32>,
    pub near_anim: bool,
    pub radius: f32,
    pub log: bool,
}

impl Default for Knobs {
    fn default() -> Self {
        Self { rate: None, near_hz: None, near_anim: false, radius: DEFAULT_RADIUS_CM, log: false }
    }
}

pub fn parse_knobs(text: &str) -> Knobs {
    let mut k = Knobs::default();
    let mut off = false;
    for line in text.lines() {
        let Some((key, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        match key.trim() {
            "off" if v == "1" => off = true,
            "rate" => k.rate = v.parse::<i32>().ok().filter(|r| (1_000..=10_000_000).contains(r)),
            "near_hz" => k.near_hz = v.parse::<f32>().ok().filter(|h| (1.0..=10_000.0).contains(h)),
            "near_anim" => k.near_anim = v == "1",
            "radius" => {
                k.radius = v
                    .parse::<f32>()
                    .ok()
                    .filter(|r| (100.0..=100_000.0).contains(r))
                    .unwrap_or(DEFAULT_RADIUS_CM);
            }
            "log" => k.log = v == "1",
            _ => {}
        }
    }
    if off {
        return Knobs { log: k.log, ..Knobs::default() };
    }
    k
}

/// Planned actions for one 100 ms pass of `NetUpdateFrequency` management:
/// - `raise`: newly nearby actors `(actor, original_hz)` to save & raise
/// - `reenforce`: already-raised nearby actors whose `NetUpdateFrequency` was reset by game
///   code (e.g. `UPrimalAIStateDinoMeleeState::OnEnd`) and needs setting back to target
/// - `restore`: actors that left radius (or feature turned off) `(actor, original_hz)`
#[derive(Debug, Default, PartialEq)]
pub struct RatePlan {
    pub raise: Vec<(usize, f32)>,
    pub reenforce: Vec<usize>,
    pub restore: Vec<(usize, f32)>,
}

pub fn plan_rates(raised: &HashMap<usize, f32>, near: &[(usize, f32)], target_hz: Option<f32>) -> RatePlan {
    let mut out = RatePlan::default();
    if let Some(hz) = target_hz {
        for &(c, now) in near {
            if raised.contains_key(&c) {
                if now < hz {
                    out.reenforce.push(c);
                }
            } else if now < hz {
                out.raise.push((c, now));
            }
        }
    }
    for (&c, &own) in raised {
        if target_hz.is_none() || !near.iter().any(|&(n, _)| n == c) {
            out.restore.push((c, own));
        }
    }
    out.restore.sort_by_key(|r| r.0);
    out
}

/// Snapshot of a `USkeletalMeshComponent`'s dedicated-server animation/hitbox flags before
/// we enable them, so leaving player radius restores the exact original state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnimFlags {
    pub update_flag: u8,
    pub flags_874: u32,
    pub flags_a10: u32,
    pub tick_flags_39: u16,
}

impl AnimFlags {
    /// Returns the enabled dedicated-server flag values (preserving all unrelated bits).
    pub fn enabled(self) -> Self {
        let mut f874 = self.flags_874;
        f874 |= BIT_ONLY_TICK_DONT_DISABLE_DEDI | BIT_ALWAYS_FORCE_KINEMATICS_DEDI;
        f874 &= !(BIT_NEVER_TICK_DEDI | BIT_FORCE_DISABLE_PHYSICS_DEDI);
        let fa10 = self.flags_a10 | BIT_DEDI_FORCE_EVERY_FRAME;
        let t39 = self.tick_flags_39 | TICK_BIT_CAN_EVER_TICK | TICK_BIT_ENABLED;
        Self { update_flag: 0, flags_874: f874, flags_a10: fa10, tick_flags_39: t39 }
    }

    /// True if all dedicated-server animation & PhysX kinematic flags are already active.
    pub fn is_enabled(self) -> bool {
        self.update_flag == 0
            && (self.flags_874 & (BIT_ONLY_TICK_DONT_DISABLE_DEDI | BIT_ALWAYS_FORCE_KINEMATICS_DEDI))
                == (BIT_ONLY_TICK_DONT_DISABLE_DEDI | BIT_ALWAYS_FORCE_KINEMATICS_DEDI)
            && (self.flags_874 & (BIT_NEVER_TICK_DEDI | BIT_FORCE_DISABLE_PHYSICS_DEDI)) == 0
            && (self.flags_a10 & BIT_DEDI_FORCE_EVERY_FRAME) != 0
            && (self.tick_flags_39 & (TICK_BIT_CAN_EVER_TICK | TICK_BIT_ENABLED))
                == (TICK_BIT_CAN_EVER_TICK | TICK_BIT_ENABLED)
    }

    /// Restores only the bits we manage back to `saved`, preserving any unrelated bits the
    /// engine mutated in the meantime (like IK/ragdoll/bUpdatedKinematics).
    pub fn restore_from(current: Self, saved: Self) -> Self {
        const MASK_874: u32 = BIT_ONLY_TICK_DONT_DISABLE_DEDI
            | BIT_NEVER_TICK_DEDI
            | BIT_FORCE_DISABLE_PHYSICS_DEDI
            | BIT_ALWAYS_FORCE_KINEMATICS_DEDI;
        const MASK_A10: u32 = BIT_DEDI_FORCE_EVERY_FRAME;
        const MASK_39: u16 = TICK_BIT_CAN_EVER_TICK;
        Self {
            update_flag: saved.update_flag,
            flags_874: (current.flags_874 & !MASK_874) | (saved.flags_874 & MASK_874),
            flags_a10: (current.flags_a10 & !MASK_A10) | (saved.flags_a10 & MASK_A10),
            tick_flags_39: (current.tick_flags_39 & !MASK_39) | (saved.tick_flags_39 & MASK_39),
        }
    }

    pub fn was_tick_enabled(self) -> bool {
        (self.tick_flags_39 & TICK_BIT_ENABLED) != 0
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct AnimPlan {
    pub enable: Vec<(usize, AnimFlags)>,
    pub reenforce: Vec<usize>,
    pub restore: Vec<(usize, AnimFlags)>,
}

pub fn plan_anim(animated: &HashMap<usize, AnimFlags>, near: &[(usize, AnimFlags)], on: bool) -> AnimPlan {
    let mut out = AnimPlan::default();
    if on {
        for &(c, cur) in near {
            if animated.contains_key(&c) {
                if !cur.is_enabled() {
                    out.reenforce.push(c);
                }
            } else if !cur.is_enabled() {
                out.enable.push((c, cur));
            }
        }
    }
    for (&c, &saved) in animated {
        if !on || !near.iter().any(|&(n, _)| n == c) {
            out.restore.push((c, saved));
        }
    }
    out.restore.sort_by_key(|r| r.0);
    out
}

#[cfg(target_os = "linux")]
pub use live::tick;

#[cfg(target_os = "linux")]
mod live {
    use super::*;
    use crate::watch::Changed;
    use crate::{players, reflect, rpc};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::io::Write;
    use std::path::Path;
    use std::time::Instant;

    const CLASS_DEFAULT_OBJECT: usize = 0xf8;
    const FMEMORY_FREE: usize = 0x1af8e30;
    const SLOT_PROCESS_EVENT: usize = 61;
    const PROCESS_EVENT: usize = 0x1d34e20;
    const STRUCT_PROPERTY_LINK: usize = 0x60;
    const FIELD_NAME: usize = 0x18;
    const PROP_OFFSET: usize = 0x4c;
    const PROP_LINK_NEXT: usize = 0x50;

    /// Verified Linux `USkeletalMeshComponent` offsets (`pdbscan server linux --disasm`).
    const MESH_FLAGS_874: usize = 0x874;
    const MESH_FLAGS_A10: usize = 0xa10;
    const MESH_TICK_FLAGS_39: usize = 0x39;
    /// `UActorComponent::SetComponentTickEnabled(bool)` (Linux `0x252afc0`, jumps to
    /// `FTickFunction::SetTickFunctionEnable` at `0x2919d80` which `arkfix` also tracks).
    const SET_COMP_TICK_ENABLED: usize = 0x252afc0;
    const SET_COMP_TICK_ENABLED_PROLOGUE: [u8; 8] = [0x55, 0x48, 0x89, 0xe5, 0x41, 0x56, 0x53, 0x41];

    struct State {
        knobs: Knobs,
        kv_present: bool,
        last_log: Option<Instant>,
        /// Characters sent faster, with their saved original `NetUpdateFrequency`.
        raised: HashMap<usize, f32>,
        /// Characters animated on the server, with their saved original mesh flags.
        animated: HashMap<usize, AnimFlags>,
        /// Weak pointers for tracked characters so destroyed actors are never written to.
        weak: HashMap<usize, reflect::WeakPtr>,
        logged_params: bool,
        tick_fn_ok: Option<bool>,
    }

    impl Default for State {
        fn default() -> Self {
            Self {
                knobs: Knobs::default(),
                kv_present: false,
                last_log: None,
                raised: HashMap::new(),
                animated: HashMap::new(),
                weak: HashMap::new(),
                logged_params: false,
                tick_fn_ok: None,
            }
        }
    }

    thread_local! {
        static STATE: RefCell<State> = RefCell::new(State::default());
    }

    /// Runs on every 100 ms `livemods` pass. Reads `net-rate.kv` only when `inotify` reports
    /// it changed (0 syscalls/tick steady-state).
    pub fn tick(dir: &Path, gm: usize, ch: &Changed) {
        if ch.has("net-rate.kv") {
            let loaded = std::fs::read_to_string(dir.join("net-rate.kv"));
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                match loaded {
                    Ok(t) => {
                        st.knobs = parse_knobs(&t);
                        st.kv_present = true;
                    }
                    Err(_) => {
                        st.knobs = Knobs::default();
                        st.kv_present = false;
                    }
                }
            });
        }

        let (knobs, kv_present, nothing_tracked) = STATE.with(|s| {
            let st = s.borrow();
            (st.knobs, st.kv_present, st.raised.is_empty() && st.animated.is_empty())
        });
        if knobs.rate.is_none() && knobs.near_hz.is_none() && !knobs.near_anim && nothing_tracked {
            return;
        }

        let t0 = Instant::now();
        let world = reflect::game_world();
        if world == 0 {
            return;
        }

        let mut conns = Vec::new();
        if let Some(driver) = reflect::get::<usize>(world, "NetDriver").filter(|&d| d != 0) {
            if let Some(rate) = knobs.rate {
                for f in ["MaxClientRate", "MaxInternetClientRate"] {
                    if let Some(o) = reflect::offset(driver, f) {
                        unsafe { *((driver + o) as *mut i32) = rate };
                    }
                }
            }
            if let Some((data, n)) = reflect::offset(driver, "ClientConnections")
                .map(|o| unsafe { (*((driver + o) as *const usize), *((driver + o + 8) as *const i32)) })
            {
                for i in 0..n.clamp(0, 256) as usize {
                    let c = unsafe { *((data + i * 8) as *const usize) };
                    if c == 0 {
                        continue;
                    }
                    if let (Some(rate), Some(o)) = (knobs.rate, reflect::offset(c, "CurrentNetSpeed")) {
                        unsafe { *((c + o) as *mut i32) = rate };
                    }
                    conns.push(reflect::get::<i32>(c, "CurrentNetSpeed").unwrap_or(-1));
                }
            }
        }

        let mut near_rates: Vec<(usize, f32)> = Vec::new();
        let mut near_anims: Vec<(usize, AnimFlags)> = Vec::new();
        let mut players_at = Vec::new();
        let need_scan = knobs.near_hz.is_some() || knobs.near_anim;
        for p in players::connected(gm) {
            let pawn = reflect::get::<usize>(p.pc, "Pawn").unwrap_or(0);
            if let Some(at) = location(pawn) {
                players_at.push(at);
                if need_scan {
                    for c in nearby_characters(world, at, knobs.radius) {
                        if !near_rates.iter().any(|n| n.0 == c) {
                            let hz = reflect::get::<f32>(c, "NetUpdateFrequency").unwrap_or(0.0);
                            near_rates.push((c, hz));
                            if knobs.near_anim
                                && let Some(af) = read_anim_flags(c)
                            {
                                near_anims.push((c, af));
                            }
                        }
                    }
                }
            }
        }

        let rplan = STATE.with(|s| plan_rates(&s.borrow().raised, &near_rates, knobs.near_hz));
        let aplan = STATE.with(|s| plan_anim(&s.borrow().animated, &near_anims, knobs.near_anim));
        let tick_ok = check_tick_fn();

        let mut anim_registered = 0usize;
        let mut anim_enabled = 0usize;
        let mut anim_has_inst = 0usize;

        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if let Some(hz) = knobs.near_hz {
                for &(c, own) in &rplan.raise {
                    set_hz(c, hz);
                    st.raised.insert(c, own);
                    st.weak.entry(c).or_insert_with(|| reflect::weak_of(c));
                }
                for &c in &rplan.reenforce {
                    set_hz(c, hz);
                }
            }
            for &(c, own) in &rplan.restore {
                if st.weak.get(&c).is_some_and(|w| reflect::weak_get(w) == c) {
                    set_hz(c, own);
                }
                st.raised.remove(&c);
                if !st.animated.contains_key(&c) {
                    st.weak.remove(&c);
                }
            }
            for &(c, saved) in &aplan.enable {
                apply_anim_enable(c, saved, tick_ok);
                st.animated.insert(c, saved);
                st.weak.entry(c).or_insert_with(|| reflect::weak_of(c));
            }
            for &c in &aplan.reenforce {
                if let Some(cur) = read_anim_flags(c) {
                    apply_anim_enable(c, cur, tick_ok);
                }
            }
            for &(c, saved) in &aplan.restore {
                if st.weak.get(&c).is_some_and(|w| reflect::weak_get(w) == c) {
                    apply_anim_restore(c, saved, tick_ok);
                }
                st.animated.remove(&c);
                if !st.raised.contains_key(&c) {
                    st.weak.remove(&c);
                }
            }
            if knobs.near_anim {
                for &c in st.animated.keys() {
                    if st.weak.get(&c).is_some_and(|w| reflect::weak_get(w) == c)
                        && let Some(mesh) = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0)
                    {
                        let tf = unsafe { *((mesh + MESH_TICK_FLAGS_39) as *const u16) };
                        if tf & TICK_BIT_REGISTERED != 0 {
                            anim_registered += 1;
                        }
                        if tf & TICK_BIT_ENABLED != 0 {
                            anim_enabled += 1;
                        }
                        if reflect::get::<usize>(mesh, "AnimScriptInstance").is_some_and(|a| a != 0) {
                            anim_has_inst += 1;
                        }
                    }
                }
            }
        });

        let should_log = (knobs.log || kv_present)
            && STATE.with(|s| {
                let mut st = s.borrow_mut();
                let due = st.last_log.is_none_or(|t| t.elapsed().as_secs_f32() >= 1.0);
                if due {
                    st.last_log = Some(Instant::now());
                }
                due
            });
        if should_log {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let animated_n = STATE.with(|s| s.borrow().animated.len());
            let line = format!(
                "{{\"t\":{unix:.3},\"rate\":{},\"near_hz\":{},\"players\":{},\"conn_speeds\":{:?},\"near\":{},\"raised\":{},\"reenforced\":{},\"restored\":{},\"animated\":{},\"anim_reg\":{},\"anim_en\":{},\"anim_inst\":{},\"ms\":{ms:.3}}}\n",
                knobs.rate.unwrap_or(0),
                knobs.near_hz.unwrap_or(0.0),
                players_at.len(),
                conns,
                near_rates.len(),
                rplan.raise.len(),
                rplan.reenforce.len(),
                rplan.restore.len(),
                animated_n,
                anim_registered,
                anim_enabled,
                anim_has_inst,
            );
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("net-rate.jsonl")) {
                let _ = f.write_all(line.as_bytes());
            }
        }
    }

    fn check_tick_fn() -> bool {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            *st.tick_fn_ok.get_or_insert_with(|| {
                let ok = unsafe {
                    std::slice::from_raw_parts(SET_COMP_TICK_ENABLED as *const u8, SET_COMP_TICK_ENABLED_PROLOGUE.len())
                        == SET_COMP_TICK_ENABLED_PROLOGUE
                };
                if !ok {
                    eprintln!("livemods: netrate: SetComponentTickEnabled prologue mismatch; mesh tick enable skipped");
                }
                ok
            })
        })
    }

    fn read_anim_flags(c: usize) -> Option<AnimFlags> {
        let mesh = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0)?;
        let update_flag = reflect::get::<u8>(mesh, "MeshComponentUpdateFlag")?;
        let flags_874 = unsafe { *((mesh + MESH_FLAGS_874) as *const u32) };
        let flags_a10 = unsafe { *((mesh + MESH_FLAGS_A10) as *const u32) };
        let tick_flags_39 = unsafe { *((mesh + MESH_TICK_FLAGS_39) as *const u16) };
        Some(AnimFlags { update_flag, flags_874, flags_a10, tick_flags_39 })
    }

    fn apply_anim_enable(c: usize, cur: AnimFlags, tick_ok: bool) {
        let Some(mesh) = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0) else { return };
        let want = cur.enabled();
        if let Some(o) = reflect::offset(mesh, "MeshComponentUpdateFlag") {
            unsafe { *((mesh + o) as *mut u8) = want.update_flag };
        }
        unsafe {
            *((mesh + MESH_FLAGS_874) as *mut u32) = want.flags_874;
            *((mesh + MESH_FLAGS_A10) as *mut u32) = want.flags_a10;
            // Ensure bCanEverTick is set before calling SetComponentTickEnabled(true).
            *((mesh + MESH_TICK_FLAGS_39) as *mut u16) |= TICK_BIT_CAN_EVER_TICK;
        }
        if tick_ok {
            let set_tick: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(SET_COMP_TICK_ENABLED) };
            set_tick(mesh, 1);
        }
    }

    fn apply_anim_restore(c: usize, saved: AnimFlags, tick_ok: bool) {
        let Some(mesh) = reflect::get::<usize>(c, "Mesh").filter(|&m| m != 0) else { return };
        let Some(cur) = read_anim_flags(c) else { return };
        let restored = AnimFlags::restore_from(cur, saved);
        if let Some(o) = reflect::offset(mesh, "MeshComponentUpdateFlag") {
            unsafe { *((mesh + o) as *mut u8) = restored.update_flag };
        }
        unsafe {
            *((mesh + MESH_FLAGS_874) as *mut u32) = restored.flags_874;
            *((mesh + MESH_FLAGS_A10) as *mut u32) = restored.flags_a10;
        }
        if tick_ok {
            let set_tick: extern "C" fn(usize, u8) = unsafe { std::mem::transmute(SET_COMP_TICK_ENABLED) };
            set_tick(mesh, if saved.was_tick_enabled() { 1 } else { 0 });
        }
        unsafe {
            *((mesh + MESH_TICK_FLAGS_39) as *mut u16) =
                (*((mesh + MESH_TICK_FLAGS_39) as *const u16) & !TICK_BIT_CAN_EVER_TICK)
                    | (restored.tick_flags_39 & TICK_BIT_CAN_EVER_TICK);
        }
    }

    fn set_hz(c: usize, hz: f32) {
        if let Some(o) = reflect::offset(c, "NetUpdateFrequency") {
            unsafe { *((c + o) as *mut f32) = hz };
        }
    }

    fn location(actor: usize) -> Option<[f32; 3]> {
        let root = reflect::get::<usize>(actor, "RootComponent").filter(|&r| r != 0)?;
        reflect::get::<[f32; 3]>(root, "RelativeLocation")
    }

    fn params_of(func: usize) -> Vec<(String, String, usize)> {
        let mut out = Vec::new();
        let mut p = unsafe { *((func + STRUCT_PROPERTY_LINK) as *const usize) };
        for _ in 0..64 {
            if p == 0 {
                break;
            }
            let name = reflect::name(unsafe { *((p + FIELD_NAME) as *const i32) }).unwrap_or_default();
            out.push((name, reflect::class_name(p), unsafe { *((p + PROP_OFFSET) as *const i32) } as usize));
            p = unsafe { *((p + PROP_LINK_NEXT) as *const usize) };
        }
        out
    }

    /// Living characters (`APrimalCharacter`: wild dinos, tamed dinos, and players) within
    /// `radius` of `at`, from the server's own octree (`UVictoryCore::FindNearbyCharactersOfClass`).
    fn nearby_characters(world: usize, at: [f32; 3], radius: f32) -> Vec<usize> {
        let vc = rpc::find_class("VictoryCore");
        let ch_cls = rpc::find_class("PrimalCharacter");
        if vc == 0 || ch_cls == 0 {
            return vec![];
        }
        let func = rpc::find_function(vc, "FindNearbyCharactersOfClass");
        let cdo = unsafe { *((vc + CLASS_DEFAULT_OBJECT) as *const usize) };
        if func == 0 || cdo == 0 {
            return vec![];
        }
        let vt = unsafe { *(cdo as *const *const usize) };
        if unsafe { *vt.add(SLOT_PROCESS_EVENT) } != PROCESS_EVENT {
            return vec![];
        }
        let params = params_of(func);
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if !st.logged_params {
                st.logged_params = true;
                eprintln!("livemods: netrate: FindNearbyCharactersOfClass params {params:?}");
            }
        });
        let mut buf = vec![0u64; 64];
        let base = buf.as_mut_ptr() as usize;
        let mut ret = None;
        let mut floats = 0;
        for (name, kind, off) in &params {
            if *off + 24 > 512 {
                return vec![];
            }
            let at_off = base + off;
            match kind.as_str() {
                "ObjectProperty" => unsafe { *(at_off as *mut usize) = world },
                "ClassProperty" => unsafe { *(at_off as *mut usize) = ch_cls },
                "StructProperty" => unsafe { *(at_off as *mut [f32; 3]) = at },
                "FloatProperty" if floats == 0 => {
                    floats += 1;
                    unsafe { *(at_off as *mut f32) = radius }
                }
                "ArrayProperty" if name == "ReturnValue" => ret = Some(*off),
                _ => {}
            }
        }
        let Some(ret) = ret else { return vec![] };
        let process: extern "C" fn(usize, usize, usize) = unsafe { std::mem::transmute(*vt.add(SLOT_PROCESS_EVENT)) };
        process(cdo, func, base);
        let (data, n) = unsafe { (*((base + ret) as *const usize), *((base + ret + 8) as *const i32)) };
        let mut out = Vec::new();
        if data != 0 {
            for i in 0..n.clamp(0, 4096) as usize {
                let c = unsafe { *((data + i * 8) as *const usize) };
                if c != 0 && reflect::get_bool(c, "bIsDead") != Some(true) {
                    out.push(c);
                }
            }
            let free: extern "C" fn(usize) = unsafe { std::mem::transmute(FMEMORY_FREE) };
            free(data);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_settings_and_drops_nonsense() {
        let k = parse_knobs("rate=1000000\nnear_hz=1000\nradius=8000\nnear_anim=1\nlog=1\n");
        assert_eq!(k, Knobs { rate: Some(1_000_000), near_hz: Some(1000.0), near_anim: true, radius: 8000.0, log: true });
        let k = parse_knobs("rate=5\nnear_hz=99999\nradius=-1");
        assert_eq!(k, Knobs::default());
        let k = parse_knobs("rate=1000000\nnear_hz=1000\noff=1\nlog=1\n");
        assert_eq!(k, Knobs { log: true, ..Knobs::default() });
    }

    #[test]
    fn raises_reenforces_after_ai_reset_and_restores_original_rate() {
        let mut raised = HashMap::new();
        let p = plan_rates(&raised, &[(1, 7.0), (2, 9.0), (3, 1200.0)], Some(1000.0));
        assert_eq!(p.raise, vec![(1, 7.0), (2, 9.0)]);
        assert!(p.reenforce.is_empty());
        assert!(p.restore.is_empty());
        raised.extend(p.raise);

        // MeleeState::OnEnd reset actor 1 back to 7.0 while it is still near; actor 2 left.
        let p = plan_rates(&raised, &[(1, 7.0)], Some(1000.0));
        assert!(p.raise.is_empty());
        assert_eq!(p.reenforce, vec![1]);
        assert_eq!(p.restore, vec![(2, 9.0)]);
        assert_eq!(raised[&1], 7.0); // original rate preserved

        // Turning off restores remaining actor to its own original rate.
        raised.remove(&2);
        let p = plan_rates(&raised, &[(1, 1000.0)], None);
        assert_eq!(p.restore, vec![(1, 7.0)]);
    }

    #[test]
    fn anim_flags_enable_and_restore_without_clobbering_unrelated_bits() {
        let stock_dino = AnimFlags {
            update_flag: 2,
            flags_874: BIT_NEVER_TICK_DEDI | BIT_FORCE_DISABLE_PHYSICS_DEDI | 0x0000_0035,
            flags_a10: 0x0000_0010,
            tick_flags_39: TICK_BIT_REGISTERED,
        };
        assert!(!stock_dino.is_enabled());
        assert!(!stock_dino.was_tick_enabled());

        let on = stock_dino.enabled();
        assert!(on.is_enabled());
        assert_eq!(on.update_flag, 0);
        assert_eq!(on.flags_874 & BIT_NEVER_TICK_DEDI, 0);
        assert_eq!(on.flags_874 & BIT_FORCE_DISABLE_PHYSICS_DEDI, 0);
        assert_ne!(on.flags_874 & BIT_ONLY_TICK_DONT_DISABLE_DEDI, 0);
        assert_ne!(on.flags_874 & BIT_ALWAYS_FORCE_KINEMATICS_DEDI, 0);
        assert_ne!(on.flags_a10 & BIT_DEDI_FORCE_EVERY_FRAME, 0);
        assert_eq!(on.flags_874 & 0x35, 0x35);

        // Simulate engine mutating an unrelated bit (e.g. bUpdatedKinematics bit 7 in a10)
        let mut mutated = on;
        mutated.flags_a10 |= 1 << 7;
        mutated.flags_874 |= 1 << 24;
        let restored = AnimFlags::restore_from(mutated, stock_dino);
        assert_eq!(restored.update_flag, 2);
        assert_eq!(restored.flags_874 & BIT_NEVER_TICK_DEDI, BIT_NEVER_TICK_DEDI);
        assert_eq!(restored.flags_874 & BIT_FORCE_DISABLE_PHYSICS_DEDI, BIT_FORCE_DISABLE_PHYSICS_DEDI);
        assert_eq!(restored.flags_874 & (1 << 24), 1 << 24);
        assert_eq!(restored.flags_a10 & BIT_DEDI_FORCE_EVERY_FRAME, 0);
        assert_eq!(restored.flags_a10 & (1 << 7), 1 << 7);
    }

    #[test]
    fn anim_plan_reenforces_if_engine_disables_mesh_tick_mid_fight() {
        let stock = AnimFlags {
            update_flag: 2,
            flags_874: BIT_NEVER_TICK_DEDI,
            flags_a10: 0,
            tick_flags_39: TICK_BIT_REGISTERED,
        };
        let mut animated = HashMap::new();
        let p = plan_anim(&animated, &[(10, stock)], true);
        assert_eq!(p.enable, vec![(10, stock)]);
        animated.insert(10, stock);

        // Engine cleared tick enable bit mid-fight -> plan_anim re-enforces.
        let mut disabled = stock.enabled();
        disabled.tick_flags_39 &= !TICK_BIT_ENABLED;
        let p = plan_anim(&animated, &[(10, disabled)], true);
        assert_eq!(p.reenforce, vec![10]);
        assert!(p.restore.is_empty());

        // Creature leaves radius -> restored to saved stock flags.
        let p = plan_anim(&animated, &[], true);
        assert_eq!(p.restore, vec![(10, stock)]);
    }
}
