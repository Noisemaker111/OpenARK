//! Reloads that never desync: the client half (the server half is crates/livemods/src/weapons).
//!
//! The crossbow, longneck and the other `bClientTriggersHandleFiring` weapons fire on this
//! machine first and learn their clip from the server's `ClientSetClipAmmo`. Stock ARK leaves the
//! player's weapon empty and idle for a full round trip after every reload animation, swallowing
//! each click in that window (`model.rs` has the reading of the game's code).
//!
//! On servers that say `weapons v1` (ours: they hold a shot that arrives before their own reload
//! ends instead of dropping it), this game fills the clip when its own `ReloadWeapon` runs, the
//! way the server's will, and matches the server's next `ClientSetClipAmmo` against it: the same
//! clip is the server agreeing (this game's clip, with any shot since, stays); another one is the
//! server overruling (its clip wins, and the reload key works again at once). `reload_refused`
//! from the server stops a reload it would not do. Everywhere, each reload's timeline goes to
//! `ark-render-diag.jsonl` as a `reload` event, so a desync shows in numbers, not by feel.
mod model;
mod netlag;

use crate::game::field::*;
use crate::ue::sym;
use game_toolkit::call::{OrigSlot, fn_addr};
use game_toolkit::ptr::GamePtr;
use model::{Answer, Config, Pending, Sample, Totals, Tracker};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};

pub const SYM_RELOAD_WEAPON: &str = "?ReloadWeapon@AShooterWeapon@@UEAAXXZ";
/// `mov [rsp+8],rcx; sub rsp,48h; mov rax,[rsp+50h]`.
pub const RELOAD_WEAPON_PROLOGUE: [u8; 14] = [0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x48, 0x48, 0x8b, 0x44, 0x24, 0x50];
pub const SYM_SET_CLIP: &str = "?ClientSetClipAmmo_Implementation@AShooterWeapon@@UEAAXH_N@Z";
/// `mov [rsp+18h],r8b; mov [rsp+10h],edx; mov [rsp+8],rcx`.
pub const SET_CLIP_PROLOGUE: [u8; 14] = [0x44, 0x88, 0x44, 0x24, 0x18, 0x89, 0x54, 0x24, 0x10, 0x48, 0x89, 0x4c, 0x24, 0x08];
pub const SYM_CLIENT_START_RELOAD: &str = "?ClientStartReload_Implementation@AShooterWeapon@@UEAAXXZ";
/// `mov [rsp+8],rcx; sub rsp,28h; mov rax,[rsp+30h]`.
pub const CLIENT_START_RELOAD_PROLOGUE: [u8; 14] = [0x48, 0x89, 0x4c, 0x24, 0x08, 0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x44, 0x24, 0x30];
const SYM_STOP_RELOAD_ANIM: &str = "?StopReloadAnimation@AShooterWeapon@@QEAAXXZ";
/// A prediction the server never answered is dropped after this long.
const ANSWER_TIMEOUT_MS: u64 = 5_000;
/// A session summary every this many reloads.
const SUMMARY_EVERY: u32 = 10;

/// `this` of every hooked member, as an address.
type WeaponFn = unsafe extern "system" fn(usize);
type SetClip = unsafe extern "system" fn(usize, i32, u8);

static ORIG_RELOAD: OrigSlot<WeaponFn> = OrigSlot::new();
static ORIG_SET_CLIP: OrigSlot<SetClip> = OrigSlot::new();
static ORIG_CLIENT_START: OrigSlot<WeaponFn> = OrigSlot::new();
static STOP_ANIM: OrigSlot<WeaponFn> = OrigSlot::new();
/// The local survivor address (Block 1 handle ptr): the weapon reads of this
/// module are `AShooterCharacter_*`, which must never go through the pawn
/// (the dino while riding). Kept as an address because `on_refused` runs
/// without a controller at hand; re-resolved from the controller every tick.
static LOCAL_SURVIVOR: AtomicUsize = AtomicUsize::new(0);
/// The joined server holds early shots (`weapons v1`): predicting a reload is safe there.
static PREDICT: AtomicBool = AtomicBool::new(false);

struct State {
    pending: Option<Pending>,
    tracker: Tracker,
    totals: Totals,
    agreed: u32,
    overruled: u32,
    unanswered: u32,
}

static STATE: Mutex<State> = Mutex::new(State { pending: None, tracker: Tracker::new(), totals: Totals::ZERO, agreed: 0, overruled: 0, unanswered: 0 });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    crate::host::elapsed_ms().unwrap_or(0)
}

pub fn install() {
    netlag::install();
    if let Some(a) = sym(SYM_STOP_RELOAD_ANIM) {
        STOP_ANIM.store(a);
    }
    let hooks: [(&str, &str, &[u8; 14], usize, &AtomicUsize); 3] = [
        ("ReloadWeapon", SYM_RELOAD_WEAPON, &RELOAD_WEAPON_PROLOGUE, fn_addr(reload_weapon_hook as WeaponFn), ORIG_RELOAD.slot()),
        ("ClientSetClipAmmo", SYM_SET_CLIP, &SET_CLIP_PROLOGUE, fn_addr(set_clip_hook as SetClip), ORIG_SET_CLIP.slot()),
        ("ClientStartReload", SYM_CLIENT_START_RELOAD, &CLIENT_START_RELOAD_PROLOGUE, fn_addr(client_start_hook as WeaponFn), ORIG_CLIENT_START.slot()),
    ];
    for (name, s, prologue, hook, orig) in hooks {
        let Some(addr) = sym(s) else {
            crate::log(&format!("weapons: symbol missing: {s}"));
            return;
        };
        if let Err(e) = unsafe { crate::host::hook_detour(addr, prologue, hook, orig) } {
            crate::log(&format!("weapons: {name} not hooked ({e})"));
            return;
        }
    }
    crate::log("weapons: reload timeline on; reload prediction waits for a server that holds early shots");
}

fn rd<T: Copy + Default>(obj: usize, off: usize) -> T {
    GamePtr::<u8>::new(obj).and_then(|p| p.read_at(off)).unwrap_or_default()
}

fn wr<T: Copy>(obj: usize, off: usize, v: T) {
    if let Some(p) = GamePtr::<u8>::new(obj) {
        p.write_at(off, v);
    }
}

fn bit(obj: usize, off: usize, mask: u32) -> bool {
    rd::<u32>(obj, off) & mask != 0
}

fn config(w: usize) -> Config {
    let wc = AShooterWeapon_WeaponConfig;
    Config {
        per_clip: rd(w, wc + FWeaponData_AmmoPerClip),
        dont_take_ammo: rd::<u8>(w, wc + FWeaponData_bDontTakeAmmoOnReload) != 0,
        full_from_single: rd::<u8>(w, wc + FWeaponData_bFullReloadFromSingleItem) != 0,
        allow_full_clip: u32::from(rd::<u8>(w, AShooterWeapon_bAllowFullClipReload)) & AShooterWeapon_bAllowFullClipReload_MASK != 0,
    }
}

fn pending_reload(w: usize) -> bool {
    bit(w, AShooterWeapon_bPendingReload, AShooterWeapon_bPendingReload_MASK)
}

fn clear_pending_reload(w: usize) {
    wr(w, AShooterWeapon_bPendingReload, rd::<u32>(w, AShooterWeapon_bPendingReload) & !AShooterWeapon_bPendingReload_MASK);
}

fn clear_blocked(w: usize) {
    wr(w, AShooterWeapon_bClientAlreadyReloaded, 0u8);
}

/// The local player's weapon, if this game fires it first.
fn own_triggered(w: usize) -> bool {
    let survivor = LOCAL_SURVIVOR.load(Acquire);
    survivor != 0
        && rd::<u8>(w, AActor_Role) < 3
        && rd::<usize>(w, AShooterWeapon_MyPawn) == survivor
        && bit(w, AShooterWeapon_bClientTriggersHandleFiring, AShooterWeapon_bClientTriggersHandleFiring_MASK)
}

fn orig_set_clip(w: usize, clip: i32, only_item: u8) {
    if let Some(f) = ORIG_SET_CLIP.load() {
        unsafe { f(w, clip, only_item) }
    }
}

/// This game's own `ReloadWeapon` (its reload animation ending): fill the clip as the server will.
unsafe extern "system" fn reload_weapon_hook(w: usize) {
    let was_pending = w != 0 && pending_reload(w);
    if let Some(f) = ORIG_RELOAD.load() {
        unsafe { f(w) };
    }
    if !was_pending || !PREDICT.load(Acquire) || !own_triggered(w) {
        return;
    }
    let clip: i32 = rd(w, AShooterWeapon_CurrentAmmoInClip);
    let ammo: i32 = rd(w, AShooterWeapon_CurrentAmmo);
    let Some(new) = model::reloaded_clip(config(w), clip, ammo) else { return };
    orig_set_clip(w, new, 0);
    let mut st = state();
    st.pending = Some(Pending { weapon: w, clip: new, at_ms: now_ms() });
    st.tracker.mark_predicted();
}

/// Every clip the server sends this game (and the item-only updates, passed straight through).
unsafe extern "system" fn set_clip_hook(w: usize, clip: i32, only_item: u8) {
    if only_item == 0 && w != 0 {
        let mut st = state();
        if let Some(p) = st.pending
            && let Some(a) = model::answer(&p, w, clip)
        {
            st.pending = None;
            match a {
                Answer::Agrees => {
                    st.agreed += 1;
                    drop(st);
                    // Keep this game's clip (a shot since the reload is already out of it).
                    orig_set_clip(w, rd(w, AShooterWeapon_CurrentAmmoInClip), 0);
                    return;
                }
                Answer::Overrules => {
                    st.overruled += 1;
                    st.tracker.mark_refused();
                    drop(st);
                    crate::diag::event("reload_overruled", &format!("server clip {clip}, predicted {}", p.clip), &format!("\"server_clip\":{clip},\"predicted\":{},\"after_ms\":{}", p.clip, now_ms().saturating_sub(p.at_ms)));
                    orig_set_clip(w, clip, 0);
                    clear_blocked(w);
                    return;
                }
            }
        }
    }
    orig_set_clip(w, clip, only_item)
}

/// The server starting the reload this game began. It arrives half a round trip after the press, or
/// later when the server held the request; once this game has filled its clip (and the tick cleared
/// `bClientAlreadyReloaded`), letting it through would play the whole reload a second time.
unsafe extern "system" fn client_start_hook(w: usize) {
    if w != 0 && state().pending.is_some_and(|p| p.weapon == w) {
        crate::diag::event("reload_echo_skipped", "server started a reload this game already finished", "");
        return;
    }
    if let Some(f) = ORIG_CLIENT_START.load() {
        unsafe { f(w) }
    }
}

/// Server message `weapons v1`: it holds early shots, so predicting reloads is safe.
pub fn on_weapons(arg: &str) {
    let on = arg.trim() == "v1";
    if PREDICT.swap(on, AcqRel) != on {
        crate::log(&format!("weapons: server {} reload prediction", if on { "allows" } else { "does not allow" }));
        crate::diag::event("reload_prediction", if on { "on" } else { "off" }, "");
    }
}

/// Server message `reload_refused <why>`: it will not do the reload this game started.
pub fn on_refused(arg: &str) {
    let survivor = LOCAL_SURVIVOR.load(Acquire);
    let w: usize = if survivor == 0 { 0 } else { rd(survivor, AShooterCharacter_CurrentWeapon) };
    let mut stopped = false;
    if w != 0 {
        if pending_reload(w) {
            clear_pending_reload(w);
            if let Some(stop) = STOP_ANIM.load() {
                unsafe { stop(w) };
            }
            stopped = true;
        }
        clear_blocked(w);
    }
    state().tracker.mark_refused();
    crate::diag::event("reload_refused", arg, &format!("\"stopped\":{stopped}"));
}

fn sample(survivor: usize) -> Option<Sample> {
    let w: usize = rd(survivor, AShooterCharacter_CurrentWeapon);
    (survivor != 0 && w != 0).then(|| Sample {
        weapon: w,
        clip: rd(w, AShooterWeapon_CurrentAmmoInClip),
        state: rd(w, AShooterWeapon_CurrentState),
        pending: pending_reload(w),
        blocked: rd::<u8>(w, AShooterWeapon_bClientAlreadyReloaded) != 0,
        wants_fire: bit(w, AShooterWeapon_bWantsToFire, AShooterWeapon_bWantsToFire_MASK),
    })
}

/// Game thread, every tick while joined.
pub fn tick(pc: usize) {
    // Survivor handle, never the pawn: CurrentWeapon through the pawn reads
    // the dino's memory while riding (Dec 13 crash shape).
    let survivor = crate::ue::player_character(std::ptr::without_provenance_mut(pc)).map_or(0, |s| s.ptr() as usize);
    LOCAL_SURVIVOR.store(survivor, Release);
    let s = sample(survivor);
    let now = now_ms();
    let mut st = state();
    if st.pending.is_some_and(|p| now.saturating_sub(p.at_ms) > ANSWER_TIMEOUT_MS) {
        st.pending = None;
        st.unanswered += 1;
    }
    let Some(r) = st.tracker.step(now, s) else { return };
    st.totals.add(&r);
    let t = st.totals;
    let (agreed, overruled, unanswered) = (st.agreed, st.overruled, st.unanswered);
    drop(st);
    let s = s.filter(|s| s.weapon == r.weapon);
    let (name, clip) = match s {
        Some(s) => (crate::agent::ui::class_name(s.weapon), s.clip),
        None => (String::new(), -1),
    };
    crate::diag::event(
        "reload",
        &format!("{name} {:?}: anim {} ms, then {} ms empty, {} clicks lost{}", r.outcome, r.anim_ms, r.dead_ms, r.fire_lost, if r.predicted { " (predicted)" } else { "" }),
        &format!(
            "\"weapon\":\"{name}\",\"outcome\":\"{:?}\",\"anim_ms\":{},\"dead_ms\":{},\"fire_lost\":{},\"restarts\":{},\"predicted\":{},\"refused\":{},\"clip\":{clip},\"prediction_on\":{}",
            r.outcome, r.anim_ms, r.dead_ms, r.fire_lost, r.restarts, r.predicted, r.refused, PREDICT.load(Acquire)
        ),
    );
    if t.reloads % SUMMARY_EVERY == 0 {
        summary(&t, agreed, overruled, unanswered);
    }
}

fn summary(t: &Totals, agreed: u32, overruled: u32, unanswered: u32) {
    let ready = t.reloads - t.swapped - t.stuck;
    let mean = if ready > 0 { t.dead_ms_sum / u64::from(ready) } else { 0 };
    crate::diag::event(
        "reload_summary",
        &format!("{} reloads: {} left the weapon empty >= {} ms (mean {mean} ms, max {} ms), {} clicks lost, {} double, {} stuck", t.reloads, t.dead, model::DEAD_MS, t.dead_ms_max, t.fire_lost, t.restarts, t.stuck),
        &format!(
            "\"reloads\":{},\"dead\":{},\"dead_mean_ms\":{mean},\"dead_max_ms\":{},\"fire_lost\":{},\"restarts\":{},\"stuck\":{},\"swapped\":{},\"predicted\":{},\"refused\":{},\"agreed\":{agreed},\"overruled\":{overruled},\"unanswered\":{unanswered}",
            t.reloads, t.dead, t.dead_ms_max, t.fire_lost, t.restarts, t.stuck, t.swapped, t.predicted, t.refused
        ),
    );
}

/// Left the server: nothing predicted outlives it.
pub fn forget() {
    PREDICT.store(false, Release);
    LOCAL_SURVIVOR.store(0, Release);
    let mut st = state();
    st.pending = None;
    let r = st.tracker.step(now_ms(), None);
    if let Some(r) = r {
        st.totals.add(&r);
    }
    let t = st.totals;
    let (a, o, u) = (st.agreed, st.overruled, st.unanswered);
    drop(st);
    if t.reloads > 0 {
        summary(&t, a, o, u);
    }
}
