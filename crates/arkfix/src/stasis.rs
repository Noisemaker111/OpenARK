//! Viewer position tracker, TickStasisForCharacter octree throttle, and ownerless far-buff skip.
use crate::gt_cell::GtConstCell;
use crate::{BIT_FAR_BUFFS, BIT_STASIS_THROTTLE, active_gt_fast};
use ark_server_abi::offsets::{WORLD_GAME_STATE, WORLD_TIME_SECONDS};
use ark_server_abi::reflect;
use ark_server_abi::ue::{FVector, gframe_counter, read_tarray};
use ark_server_abi::world::{actor_root_location, game_world};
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
    used_len: usize,
    next_evict: usize,
}

impl StasisCache {
    const fn new() -> Self {
        Self {
            world: 0,
            entries: [StasisEntry { character: 0, x: 0.0, y: 0.0, z: 0.0, last_time: 0.0, valid: false }; 256],
            used_len: 0,
            next_evict: 0,
        }
    }
}

static STASIS_CACHE: GtConstCell<StasisCache> = GtConstCell::new(StasisCache::new());

pub(crate) extern "C" fn tick_stasis_for_character(world: usize, character: usize, at: FVector) {
    let original: extern "C" fn(usize, usize, FVector) =
        unsafe { std::mem::transmute(TICK_STASIS_ORIG.load(Ordering::Relaxed)) };
    let root_loc = if character == 0 { None } else { actor_root_location(character) };
    note_viewer(root_loc.unwrap_or(at));
    if !active_gt_fast(BIT_STASIS_THROTTLE) || world == 0 {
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
    const REFRESH_SECS: f64 = 3.0; // 0.33 Hz stationary refresh vs 10-15 s stasis grace period (instant on >2.5 m move)

    let should_skip = {
        let sc = unsafe { STASIS_CACHE.get_mut() };
        if sc.world != world {
            sc.world = world;
            let used = sc.used_len;
            for e in &mut sc.entries[..used] {
                e.valid = false;
            }
            sc.used_len = 0;
            sc.next_evict = 0;
        }
        let mut match_idx: Option<usize> = None;
        let mut free_idx: Option<usize> = None;
        for (i, e) in sc.entries[..sc.used_len].iter().enumerate() {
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
                true
            } else {
                e.x = loc.x;
                e.y = loc.y;
                e.z = loc.z;
                e.last_time = world_time;
                false
            }
        } else {
            let slot = if let Some(i) = free_idx {
                i
            } else if sc.used_len < sc.entries.len() {
                let i = sc.used_len;
                sc.used_len += 1;
                i
            } else {
                let s = sc.next_evict;
                sc.next_evict = (s + 1) & 255;
                s
            };
            sc.entries[slot] = StasisEntry { character, x: loc.x, y: loc.y, z: loc.z, last_time: world_time, valid: true };
            false
        }
    };

    if !should_skip {
        original(world, character, at);
    }
}

const VIEWER_SLOTS: usize = 128;
const VIEWER_FRAMES: u64 = 30;

/// Zero-alloc, deduplicated per-frame viewer cache on the game thread so `adaptive` and
/// `cpu_matinee` scan only unique active players (~1-30) instead of 128 ring-buffer duplicates.
struct DedupViewers {
    cur_frame: u64,
    cur: Vec<FVector>,
    prev_frame: u64,
    prev: Vec<FVector>,
}

impl DedupViewers {
    const fn new() -> Self {
        Self { cur_frame: 0, cur: Vec::new(), prev_frame: 0, prev: Vec::new() }
    }

    #[inline]
    fn record(&mut self, frame: u64, at: FVector) {
        if frame != self.cur_frame {
            if !self.cur.is_empty() {
                std::mem::swap(&mut self.prev, &mut self.cur);
                self.prev_frame = self.cur_frame;
                self.cur.clear();
            }
            self.cur_frame = frame;
        }
        // Deduplicate positions within 10 cm (e.g. multiple calls for same character in one frame).
        for existing in &self.cur {
            let dx = existing.x - at.x;
            let dy = existing.y - at.y;
            if dx * dx + dy * dy < 100.0 {
                return;
            }
        }
        if self.cur.len() < VIEWER_SLOTS {
            self.cur.push(at);
        }
    }

    #[inline]
    fn fill(&self, frame: u64, out: &mut Vec<FVector>) {
        out.clear();
        if !self.cur.is_empty() && frame.wrapping_sub(self.cur_frame) <= VIEWER_FRAMES {
            out.extend_from_slice(&self.cur);
            if frame == self.cur_frame
                && !self.prev.is_empty()
                && frame.wrapping_sub(self.prev_frame) <= VIEWER_FRAMES
                && self.prev.len() > self.cur.len()
            {
                // Mid-frame: include viewers seen on the previous frame not yet reported this frame.
                for p in &self.prev {
                    if !out.iter().any(|c| {
                        let dx = c.x - p.x;
                        let dy = c.y - p.y;
                        dx * dx + dy * dy < 2500.0
                    }) {
                        out.push(*p);
                    }
                }
            }
        } else if !self.prev.is_empty() && frame.wrapping_sub(self.prev_frame) <= VIEWER_FRAMES {
            out.extend_from_slice(&self.prev);
        }
    }

    #[inline]
    fn any_within(&self, frame: u64, at: FVector, d2: f32) -> bool {
        let check = |list: &[FVector]| {
            list.iter().any(|v| {
                let (dx, dy, dz) = (at.x - v.x, at.y - v.y, at.z - v.z);
                dx * dx + dy * dy + dz * dz < d2
            })
        };
        if !self.cur.is_empty() && frame.wrapping_sub(self.cur_frame) <= VIEWER_FRAMES && check(&self.cur) {
            return true;
        }
        !self.prev.is_empty() && frame.wrapping_sub(self.prev_frame) <= VIEWER_FRAMES && check(&self.prev)
    }
}

static DEDUP_VIEWERS: GtConstCell<DedupViewers> = GtConstCell::new(DedupViewers::new());

fn note_viewer(at: FVector) {
    let frame = gframe_counter();
    unsafe { DEDUP_VIEWERS.get_mut().record(frame, at) };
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

pub(crate) fn fill_active_viewer_positions(out: &mut Vec<FVector>) {
    if !STASIS_HOOK_ACTIVE.load(Ordering::Acquire) {
        *out = fallback_player_positions();
        return;
    }
    let frame = gframe_counter();
    unsafe { DEDUP_VIEWERS.get().fill(frame, out) };
}

pub(crate) fn active_viewer_positions() -> Vec<FVector> {
    let mut out = Vec::with_capacity(32);
    fill_active_viewer_positions(&mut out);
    out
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
    let d2 = dist * dist;
    unsafe { DEDUP_VIEWERS.get().any_within(frame, at, d2) }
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
    if active_gt_fast(BIT_FAR_BUFFS) && ownerless_buff(buff) {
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
