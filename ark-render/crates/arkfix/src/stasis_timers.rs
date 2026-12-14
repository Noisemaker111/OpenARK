//! Parks stasised actors' SetTimerForNextTick Blueprint busy-loops and resumes them on unstasis.
use crate::{BIT_STASIS_TIMERS, BIT_WAVE25_OPT, active, active_gt_fast};
use ark_server_abi::offsets::{
    ACTOR_INSTIGATOR, ACTOR_OWNER, ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, ACTOR_TEAM, COMBAT_RADIUS_CM,
    OBJ_CLASS, OBJ_NAME, STRUCT_SUPER, WILD_TEAM_MAX,
};
use ark_server_abi::reflect::fname_eq_ascii;
use ark_server_abi::ue::{FVector, WeakPtr, gframe_counter, is_canonical_ptr, weak_get};
use ark_server_abi::world::actor_root_location;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicUsize, Ordering};

// AActor::Stasis only clears looping timers; non-looping SetTimerForNextTick chains on
// stasised creatures (Ichthyornis, Thylacoleo, Megalania) keep running the BP VM 120x/s.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct TimerUnifiedDelegate {
    func_delegate: usize, // +0x00 (null for dynamic BP delegates)
    weak: WeakPtr,        // +0x08
    func_name: u64,       // +0x10 (FName)
    quick_cache: usize,   // +0x18
}

struct ParkedNextTick {
    mgr: usize,
    del: TimerUnifiedDelegate,
    allow_dup: u8,
}

/// Stock ARK server tick period (30 Hz): looping Blueprint timers with `Rate < 1/30 s`
/// (e.g. `Dynamic_PhysicsVolume_Hazard_Acid_C::Tick` with `Rate = 0.0, bLoop = true`) run at
/// 4x stock speed on a 120 Hz server and rescale giant PhysX volumes every frame.
pub const STOCK_LOOP_TIMER_MIN_RATE_S: f32 = 1.0 / 30.0;
/// Far-from-all-players (`>= 150 m`) rate for over-ticking wild/world looping BP timers (2 Hz).
/// Keeps worst-case wakeup latency <= 0.5 s at the 150 m boundary while cutting work 60x at 120 Hz.
pub const FAR_LOOP_TIMER_RATE_S: f32 = 0.5;

/// Computes the target `FTimerData::Rate` for a looping Blueprint timer (`bLoop == 1`) on a
/// wild/world non-core actor (`team < WILD_TEAM_MAX`). Returns `None` if the timer already runs
/// at `<= 30 Hz` (`orig_rate >= 1/30 s - 1 ms`) or is negative/NaN.
#[inline]
pub fn compute_overticking_loop_timer_rate(orig_rate: f32, dist_cm: f32, enabled: bool) -> Option<f32> {
    if !orig_rate.is_finite() || orig_rate < 0.0 || orig_rate >= STOCK_LOOP_TIMER_MIN_RATE_S - 0.001 {
        return None;
    }
    if !enabled {
        return Some(orig_rate);
    }
    if dist_cm >= COMBAT_RADIUS_CM {
        Some(FAR_LOOP_TIMER_RATE_S)
    } else {
        Some(STOCK_LOOP_TIMER_MIN_RATE_S)
    }
}

struct StasisTimerState {
    parked: Vec<ParkedNextTick>,
    is_actor_cache: HashMap<usize, bool>,
    is_core_cache: HashMap<usize, bool>,
    /// Tracks original `Rate` for looping BP timers normalized by Wave 25 (`(weak, func_name) -> orig_rate`)
    /// so we can cleanly restore `orig_rate` on A/B disable, player approach, or hot-swap.
    orig_loop_rates: HashMap<(WeakPtr, u64), f32>,
    viewers: Vec<FVector>,
}

impl StasisTimerState {
    fn new() -> Self {
        Self {
            parked: Vec::with_capacity(256),
            is_actor_cache: HashMap::with_capacity(512),
            is_core_cache: HashMap::with_capacity(512),
            orig_loop_rates: HashMap::with_capacity(64),
            viewers: Vec::with_capacity(64),
        }
    }

    fn is_core_actor(&mut self, obj: usize) -> bool {
        if obj < 0x10000 {
            return true;
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        if cls < 0x10000 {
            return true;
        }
        if let Some(&res) = self.is_core_cache.get(&cls) {
            return res;
        }
        let mut cur = cls;
        let mut core = false;
        for _ in 0..32 {
            if cur < 0x10000 {
                break;
            }
            let name_idx = unsafe { *((cur + OBJ_NAME) as *const i32) };
            if fname_eq_ascii(name_idx, b"PlayerController")
                || fname_eq_ascii(name_idx, b"ShooterCharacter")
                || fname_eq_ascii(name_idx, b"GameMode")
                || fname_eq_ascii(name_idx, b"GameState")
                || fname_eq_ascii(name_idx, b"WorldSettings")
                || fname_eq_ascii(name_idx, b"DayCycleManager")
                || fname_eq_ascii(name_idx, b"PlayerState")
                || fname_eq_ascii(name_idx, b"GameSession")
                || fname_eq_ascii(name_idx, b"ShooterProjectile")
                || fname_eq_ascii(name_idx, b"PrimalProjectile")
                || fname_eq_ascii(name_idx, b"MatineeActorManager")
            {
                core = true;
                break;
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        }
        self.is_core_cache.insert(cls, core);
        core
    }

    fn is_actor(&mut self, obj: usize) -> bool {
        if obj == 0 {
            return false;
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        if cls == 0 {
            return false;
        }
        if let Some(&res) = self.is_actor_cache.get(&cls) {
            return res;
        }
        let mut cur = cls;
        let mut found = false;
        for _ in 0..32 {
            if cur == 0 {
                break;
            }
            let name_idx = unsafe { *((cur + OBJ_NAME) as *const i32) };
            if fname_eq_ascii(name_idx, b"Actor") {
                found = true;
                break;
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        }
        self.is_actor_cache.insert(cls, found);
        found
    }
}

#[inline]
pub(crate) unsafe fn actor_is_stasised(actor: usize) -> bool {
    (unsafe { *((actor + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0
}

#[inline]
unsafe fn actor_or_owner_stasised(actor: usize) -> bool {
    if unsafe { actor_is_stasised(actor) } {
        return true;
    }
    if active_gt_fast(BIT_WAVE25_OPT) {
        let owner = unsafe { *((actor + ACTOR_OWNER) as *const usize) };
        if is_canonical_ptr(owner) && unsafe { actor_is_stasised(owner) } {
            return true;
        }
        let inst = unsafe { *((actor + ACTOR_INSTIGATOR) as *const usize) };
        if is_canonical_ptr(inst) && unsafe { actor_is_stasised(inst) } {
            return true;
        }
    }
    false
}

static LAST_TIMER_MGR: AtomicUsize = AtomicUsize::new(0);

pub(crate) static SET_NEXT_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) static TIMER_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
static PARKED_TIMER_COUNT: AtomicUsize = AtomicUsize::new(0);
static STASIS_TIMERS: OnceLock<Mutex<StasisTimerState>> = OnceLock::new();

fn stasis_timers() -> &'static Mutex<StasisTimerState> {
    STASIS_TIMERS.get_or_init(|| Mutex::new(StasisTimerState::new()))
}

pub(crate) extern "C" fn set_timer_for_next_tick(mgr: usize, del_ptr: *const TimerUnifiedDelegate, allow_dup: u8) {
    let original: extern "C" fn(usize, *const TimerUnifiedDelegate, u8) =
        unsafe { std::mem::transmute(SET_NEXT_TICK_ORIG.load(Ordering::Relaxed)) };
    if active(BIT_STASIS_TIMERS) && !del_ptr.is_null() {
        let del = unsafe { *del_ptr };
        if del.func_delegate == 0 && del.weak.object_index >= 0 {
            let obj = weak_get(&del.weak);
            if obj != 0 {
                let mut st = stasis_timers().lock().unwrap_or_else(|e| e.into_inner());
                if st.is_actor(obj) && unsafe { actor_or_owner_stasised(obj) } {
                    if allow_dup == 0
                        && st.parked.iter().any(|p| {
                            p.mgr == mgr
                                && p.del.weak == del.weak
                                && p.del.func_name == del.func_name
                        })
                    {
                        return;
                    }
                    st.parked.push(ParkedNextTick { mgr, del, allow_dup });
                    PARKED_TIMER_COUNT.store(st.parked.len(), Ordering::Relaxed);
                    return;
                }
            }
        }
    }
    original(mgr, del_ptr, allow_dup);
}

pub(crate) extern "C" fn timer_manager_tick(mgr: usize, delta: f32) {
    let original: extern "C" fn(usize, f32) =
        unsafe { std::mem::transmute(TIMER_TICK_ORIG.load(Ordering::Relaxed)) };
    if PARKED_TIMER_COUNT.load(Ordering::Relaxed) != 0 {
        let enabled = active(BIT_STASIS_TIMERS);
        if !enabled || (gframe_counter() & 7) == 0 {
            let set_orig: extern "C" fn(usize, *const TimerUnifiedDelegate, u8) =
                unsafe { std::mem::transmute(SET_NEXT_TICK_ORIG.load(Ordering::Relaxed)) };
            let mut to_resume: Vec<(TimerUnifiedDelegate, u8)> = Vec::new();
            {
                let mut st = stasis_timers().lock().unwrap_or_else(|e| e.into_inner());
                let mut i = 0;
                while i < st.parked.len() {
                    if st.parked[i].mgr != mgr {
                        i += 1;
                        continue;
                    }
                    let obj = weak_get(&st.parked[i].del.weak);
                    if obj == 0 {
                        st.parked.swap_remove(i);
                        continue;
                    }
                    if !enabled || !unsafe { actor_or_owner_stasised(obj) } {
                        let item = st.parked.swap_remove(i);
                        to_resume.push((item.del, item.allow_dup));
                        continue;
                    }
                    i += 1;
                }
                PARKED_TIMER_COUNT.store(st.parked.len(), Ordering::Relaxed);
            }
            for (del, allow_dup) in to_resume {
                set_orig(mgr, &del, allow_dup);
            }
        }
    }
    LAST_TIMER_MGR.store(mgr, Ordering::Relaxed);
    let wave25_on = active_gt_fast(BIT_WAVE25_OPT);
    if (gframe_counter() & 31) == 0 {
        unsafe { pace_overticking_loop_timers(mgr, wave25_on) };
    }
    crate::prefetch::due_timers(mgr, delta);
    original(mgr, delta);
}

/// Normalizes `bLoop == 1, Rate < 1/30 s` Blueprint timers on wild/world non-core actors in
/// `FTimerManager`'s sorted doubly-linked list (`*(mgr + 0x08)`, next at `+0x40`):
/// - `< 150 m` from any player: stock `30 Hz` (`1/30 s`)
/// - `>= 150 m` from all players: `2 Hz` (`0.5 s`, wakes within <= 0.5 s at 150 m boundary)
/// - `wave25 == false`: restores exact original `Rate`.
/// Only mutates `FTimerData::Rate` (`+0x0c`), never `ExpireTime` (`+0x10`), preserving the
/// sorted linked-list invariant 100%.
unsafe fn pace_overticking_loop_timers(mgr: usize, enabled: bool) {
    if mgr < 0x10000 {
        return;
    }
    let head = unsafe { *((mgr + 0x08) as *const usize) };
    if head < 0x10000 {
        return;
    }
    let next_off = if unsafe { *((head + 0x48) as *const usize) } >= 0x10000 { 0x48 } else { 0x40 };
    let mut st = stasis_timers().lock().unwrap_or_else(|e| e.into_inner());
    if !enabled && st.orig_loop_rates.is_empty() {
        return;
    }
    crate::stasis::fill_active_viewer_positions(&mut st.viewers);
    let mut cur = head;
    let mut visited = 0u32;
    while cur >= 0x10000 && visited < 100_000 {
        visited += 1;
        let b_loop = unsafe { *(cur as *const u8) };
        let func_del = unsafe { *((cur + 0x18) as *const usize) };
        if b_loop != 0 && func_del == 0 {
            let weak = unsafe { *((cur + 0x20) as *const WeakPtr) };
            let fname_raw = unsafe { *((cur + 0x28) as *const u64) };
            let key = (weak, fname_raw);
            let rate_ptr = (cur + 0x0c) as *mut f32;
            let cur_rate = unsafe { *rate_ptr };
            let orig_rate = if let Some(&saved) = st.orig_loop_rates.get(&key) {
                saved
            } else if enabled && cur_rate.is_finite() && cur_rate >= 0.0 && cur_rate < STOCK_LOOP_TIMER_MIN_RATE_S - 0.001 {
                cur_rate
            } else {
                cur = unsafe { *((cur + next_off) as *const usize) };
                continue;
            };
            let obj = weak_get(&weak);
            if obj >= 0x10000 && st.is_actor(obj) && !st.is_core_actor(obj) {
                let team = unsafe { *((obj + ACTOR_TEAM) as *const i32) };
                if team < WILD_TEAM_MAX {
                    let dist_cm = if let Some(at) = actor_root_location(obj) {
                        if st.viewers.is_empty() {
                            f32::INFINITY
                        } else {
                            st.viewers
                                .iter()
                                .map(|v| {
                                    let dx = at.x - v.x;
                                    let dy = at.y - v.y;
                                    let dz = at.z - v.z;
                                    dx * dx + dy * dy + dz * dz
                                })
                                .fold(f32::INFINITY, f32::min)
                                .sqrt()
                        }
                    } else {
                        0.0
                    };
                    if let Some(target_rate) = compute_overticking_loop_timer_rate(orig_rate, dist_cm, enabled) {
                        if enabled {
                            st.orig_loop_rates.entry(key).or_insert(orig_rate);
                        }
                        if (cur_rate - target_rate).abs() > 1e-5 {
                            unsafe { *rate_ptr = target_rate };
                        }
                    }
                }
            }
        }
        cur = unsafe { *((cur + next_off) as *const usize) };
    }
    if !enabled {
        st.orig_loop_rates.clear();
    } else if st.orig_loop_rates.len() > 2048 {
        st.orig_loop_rates.retain(|(w, _), _| weak_get(w) != 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave25_overticking_loop_timer_rate_normalization() {
        // Rate = 0.0 (Dynamic_PhysicsVolume_Hazard_Acid_C::Tick): 2 Hz when >=150m, 30 Hz when <150m.
        assert_eq!(compute_overticking_loop_timer_rate(0.0, 25_000.0, true), Some(FAR_LOOP_TIMER_RATE_S));
        assert_eq!(compute_overticking_loop_timer_rate(0.0, 5_000.0, true), Some(STOCK_LOOP_TIMER_MIN_RATE_S));
        // Disabled -> restores exact original rate.
        assert_eq!(compute_overticking_loop_timer_rate(0.0, 25_000.0, false), Some(0.0));
        // Normal timers (>= 30 Hz period, e.g. 0.1s UpdateWaterLine or 90s audio) are untouched.
        assert_eq!(compute_overticking_loop_timer_rate(0.100, 25_000.0, true), None);
        assert_eq!(compute_overticking_loop_timer_rate(1.0 / 30.0, 25_000.0, true), None);
        assert_eq!(compute_overticking_loop_timer_rate(-1.0, 25_000.0, true), None);
    }
}

/// Flushes parked timers and restores normalized loop timer rates before a hot-swap.
pub(crate) fn flush_parked_timers() {
    let mgr = LAST_TIMER_MGR.load(Ordering::Relaxed);
    if mgr >= 0x10000 {
        unsafe { pace_overticking_loop_timers(mgr, false) };
    }
    let set_orig_addr = SET_NEXT_TICK_ORIG.load(Ordering::Relaxed);
    if set_orig_addr == 0 || PARKED_TIMER_COUNT.load(Ordering::Relaxed) == 0 {
        return;
    }
    let set_orig: extern "C" fn(usize, *const TimerUnifiedDelegate, u8) = unsafe { std::mem::transmute(set_orig_addr) };
    let items: Vec<ParkedNextTick> = {
        let mut st = stasis_timers().lock().unwrap_or_else(|e| e.into_inner());
        PARKED_TIMER_COUNT.store(0, Ordering::Relaxed);
        std::mem::take(&mut st.parked)
    };
    for item in items {
        if item.mgr != 0 && weak_get(&item.del.weak) != 0 {
            set_orig(item.mgr, &item.del, item.allow_dup);
        }
    }
}
