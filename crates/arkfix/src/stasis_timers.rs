//! Parks stasised actors' SetTimerForNextTick Blueprint busy-loops and resumes them on unstasis.
use crate::{BIT_STASIS_TIMERS, active};
use ark_server_abi::offsets::{ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, OBJ_CLASS, OBJ_NAME, STRUCT_SUPER};
use ark_server_abi::reflect::fname_eq_ascii;
use ark_server_abi::ue::{WeakPtr, gframe_counter, weak_get};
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

struct StasisTimerState {
    parked: Vec<ParkedNextTick>,
    is_actor_cache: HashMap<usize, bool>,
}

impl StasisTimerState {
    fn new() -> Self {
        Self { parked: Vec::with_capacity(256), is_actor_cache: HashMap::with_capacity(512) }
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
                if st.is_actor(obj) && unsafe { actor_is_stasised(obj) } {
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
                    if !enabled || !unsafe { actor_is_stasised(obj) } {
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
    original(mgr, delta);
}

/// Flushes parked timers back into the engine before a hot-swap so zero BP timers are dropped.
pub(crate) fn flush_parked_timers() {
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
