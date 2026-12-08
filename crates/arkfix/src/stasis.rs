//! Viewer position tracker, TickStasisForCharacter octree throttle, and ownerless far-buff skip.
use crate::{BIT_FAR_BUFFS, BIT_STASIS_THROTTLE, active};
use ark_server_abi::offsets::{WORLD_GAME_STATE, WORLD_TIME_SECONDS};
use ark_server_abi::reflect;
use ark_server_abi::ue::{FVector, gframe_counter, read_tarray};
use ark_server_abi::world::{actor_root_location, game_world};
use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// Movement/distance-gated AShooterPlayerController::TickStasisForCharacter (0xf4e8c0):
// skips redundant 150-250 m octree overlap queries when a player moved <2.5 m within 0.75 s.
pub(crate) static TICK_STASIS_ORIG: AtomicUsize = AtomicUsize::new(0);
static STASIS_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(crate) fn mark_stasis_hook_active() {
    STASIS_HOOK_ACTIVE.store(true, Ordering::Release);
}

#[derive(Clone, Copy)]
struct StasisEntry {
    character: usize,
    x: f32,
    y: f32,
    z: f32,
    last_time: f64,
    valid: bool,
}

struct StasisCache {
    world: usize,
    entries: [StasisEntry; 256],
    next_evict: usize,
}

impl StasisCache {
    const fn new() -> Self {
        Self {
            world: 0,
            entries: [StasisEntry { character: 0, x: 0.0, y: 0.0, z: 0.0, last_time: 0.0, valid: false }; 256],
            next_evict: 0,
        }
    }
}

thread_local! {
    static STASIS_CACHE: RefCell<StasisCache> = const { RefCell::new(StasisCache::new()) };
}

pub(crate) extern "C" fn tick_stasis_for_character(world: usize, character: usize, at: FVector) {
    let original: extern "C" fn(usize, usize, FVector) =
        unsafe { std::mem::transmute(TICK_STASIS_ORIG.load(Ordering::Relaxed)) };
    let root_loc = if character == 0 { None } else { actor_root_location(character) };
    note_viewer(root_loc.unwrap_or(at));
    if !active(BIT_STASIS_THROTTLE) || world == 0 {
        original(world, character, at);
        return;
    }
    let world_time = unsafe { *((world + WORLD_TIME_SECONDS) as *const f64) };
    let loc = match (character, root_loc) {
        (0, _) => at,
        (_, Some(l)) => l,
        _ => {
            original(world, character, at);
            return;
        }
    };

    const MAX_DIST_SQ: f32 = 250.0 * 250.0;
    const REFRESH_SECS: f64 = 0.75; // 1.33 Hz stationary refresh vs 10-15 s stasis grace period

    let should_skip = STASIS_CACHE.with(|cell| {
        let mut sc = cell.borrow_mut();
        if sc.world != world {
            sc.world = world;
            for e in &mut sc.entries {
                e.valid = false;
            }
            sc.next_evict = 0;
        }
        let mut match_idx: Option<usize> = None;
        let mut free_idx: Option<usize> = None;
        for (i, e) in sc.entries.iter().enumerate() {
            if !e.valid {
                if free_idx.is_none() {
                    free_idx = Some(i);
                }
                continue;
            }
            if character != 0 {
                if e.character == character {
                    match_idx = Some(i);
                    break;
                }
            } else if e.character == 0 {
                let (dx, dy, dz) = (loc.x - e.x, loc.y - e.y, loc.z - e.z);
                if dx * dx + dy * dy + dz * dz < MAX_DIST_SQ {
                    match_idx = Some(i);
                    break;
                }
            }
        }
        if let Some(i) = match_idx {
            let e = &mut sc.entries[i];
            let (dx, dy, dz) = (loc.x - e.x, loc.y - e.y, loc.z - e.z);
            let dt = world_time - e.last_time;
            if dt >= 0.0 && dt < REFRESH_SECS && (dx * dx + dy * dy + dz * dz) < MAX_DIST_SQ {
                return true;
            }
            e.x = loc.x;
            e.y = loc.y;
            e.z = loc.z;
            e.last_time = world_time;
            return false;
        }
        let slot = free_idx.unwrap_or_else(|| {
            let s = sc.next_evict;
            sc.next_evict = (s + 1) & 255;
            s
        });
        sc.entries[slot] = StasisEntry { character, x: loc.x, y: loc.y, z: loc.z, last_time: world_time, valid: true };
        false
    });

    if !should_skip {
        original(world, character, at);
    }
}

struct Viewer {
    at: FVector,
    frame: u64,
}
const VIEWER_SLOTS: usize = 128;
const VIEWER_FRAMES: u64 = 30;
static VIEWERS: Mutex<([Viewer; VIEWER_SLOTS], usize)> =
    Mutex::new(([const { Viewer { at: FVector { x: 0.0, y: 0.0, z: 0.0 }, frame: 0 } }; VIEWER_SLOTS], 0));

fn note_viewer(at: FVector) {
    let frame = gframe_counter();
    let mut v = VIEWERS.lock().unwrap_or_else(|e| e.into_inner());
    let i = v.1;
    v.0[i] = Viewer { at, frame };
    v.1 = (i + 1) % VIEWER_SLOTS;
}

/// Fallback player-pawn positions from `GameState->PlayerArray` when `TickStasisForCharacter`
/// failed to attach, so adaptive tick and far-buff filtering never drop to 0 viewers silently.
fn fallback_player_positions() -> Vec<FVector> {
    let world = game_world();
    if world < 0x10000 {
        return Vec::new();
    }
    let gs = unsafe { *((world + WORLD_GAME_STATE) as *const usize) };
    if gs < 0x10000 {
        return Vec::new();
    }
    let Some(off) = reflect::offset(gs, "PlayerArray") else { return Vec::new() };
    let (data, num) = unsafe { read_tarray(gs + off) };
    if data.is_null() || num == 0 {
        return Vec::new();
    }
    let ptrs = data as *const usize;
    let mut out = Vec::with_capacity(num.min(128));
    for i in 0..num.min(128) {
        let ps = unsafe { *ptrs.add(i) };
        let pc = reflect::get::<usize>(ps, "Owner").unwrap_or(0);
        let pawn = reflect::get::<usize>(pc, "Pawn").unwrap_or(0);
        if let Some(loc) = actor_root_location(pawn) {
            out.push(loc);
        }
    }
    out
}

pub(crate) fn active_viewer_positions() -> Vec<FVector> {
    if !STASIS_HOOK_ACTIVE.load(Ordering::Acquire) {
        return fallback_player_positions();
    }
    let frame = gframe_counter();
    let v = VIEWERS.lock().unwrap_or_else(|e| e.into_inner());
    v.0.iter()
        .filter(|e| e.frame != 0 && frame.wrapping_sub(e.frame) <= VIEWER_FRAMES)
        .map(|e| e.at)
        .collect()
}

pub(crate) fn nearest_viewer_dist_cm(at: FVector) -> Option<f32> {
    let viewers = active_viewer_positions();
    let mut best_sq = f32::INFINITY;
    for v in viewers {
        let (dx, dy, dz) = (at.x - v.x, at.y - v.y, at.z - v.z);
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 < best_sq {
            best_sq = d2;
        }
    }
    best_sq.is_finite().then(|| best_sq.sqrt())
}

fn viewer_within(at: FVector, dist: f32) -> bool {
    if !STASIS_HOOK_ACTIVE.load(Ordering::Acquire) {
        let d2 = dist * dist;
        return fallback_player_positions().iter().any(|v| {
            let (dx, dy, dz) = (at.x - v.x, at.y - v.y, at.z - v.z);
            dx * dx + dy * dy + dz * dz < d2
        });
    }
    let frame = gframe_counter();
    let v = VIEWERS.lock().unwrap_or_else(|e| e.into_inner());
    let d2 = dist * dist;
    v.0.iter().any(|e| {
        e.frame != 0 && frame.wrapping_sub(e.frame) <= VIEWER_FRAMES && {
            let (dx, dy, dz) = (at.x - e.at.x, at.y - e.at.y, at.z - e.at.z);
            dx * dx + dy * dy + dz * dz < d2
        }
    })
}

// ---------------------------------------------------------------------------
// APrimalBuff::Tick (0x9b48e0) — skips ownerless world hazards >1 km from players
// (Genesis underwater cyclones/bubbles/volcanoes ran 615 m octree queries on empty maps;
// buffs whose class overrides Tick natively always run.)
// ---------------------------------------------------------------------------
pub(crate) static BUFF_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(crate) const BUFF_TICK_ADDR: usize = 0x9b48e0;
const BUFF_TICK_VSLOT: usize = 189;
const BUFF_INSTIGATOR_OFF: usize = 0x218;
const BUFF_TARGET_INDEX_OFF: usize = 0x548;
const BUFF_NEAR_CM: f32 = 100_000.0;

pub(crate) extern "C" fn primal_buff_tick(buff: usize, dt: f32) {
    let original: extern "C" fn(usize, f32) = unsafe { std::mem::transmute(BUFF_TICK_ORIG.load(Ordering::Relaxed)) };
    if active(BIT_FAR_BUFFS) && ownerless_buff(buff) {
        if let Some(at) = actor_root_location(buff)
            && !viewer_within(at, BUFF_NEAR_CM)
        {
            return;
        }
    }
    original(buff, dt);
}

fn ownerless_buff(buff: usize) -> bool {
    unsafe {
        let vtable = *(buff as *const usize);
        *((buff + BUFF_INSTIGATOR_OFF) as *const usize) == 0
            && *((buff + BUFF_TARGET_INDEX_OFF) as *const i32) < 0
            && *((vtable + BUFF_TICK_VSLOT * 8) as *const usize) == BUFF_TICK_ADDR
    }
}
