//! Frame-counted game rules at stock-30 pace (`BIT_STOCK_CADENCE`). Stock ARK steps a few world
//! rules once per frame, not per second (`ark_server_abi::cadence` lists them): at
//! `NetServerMaxTickRate=120` a zone manager came round for its spawn refill 4x as often as at the
//! stock 30, harvested trees and rocks were checked for regrowth 4x as often, and a wild dino 92 ms
//! inside a rock was destroyed as stuck where stock waits 367 ms (Jon 12/14: "I just wanted shit to
//! be quicker. I didn't necessarily want shit to spawn more").
//!
//! A world-time clock takes one stock step per 1/30 s of `AShooterGameMode::Tick` delta (at most one
//! per frame, as a stock server short of 30 Hz also runs one per frame). On a step the game mode's
//! once-a-frame block runs as stock; between steps it is skipped. `BadFloorPenetrationCount` is
//! kept in stock frames: each frame a character spends in its floor adds `dt * 30`. At 30 Hz (a
//! frame of 30 ms or more) every frame is a step and the count is stock's own.
use crate::BIT_STOCK_CADENCE;
use crate::hotswap::attach_hook_replace;
use ark_server_abi::cadence::*;
use ark_server_abi::offsets::TAG_FRIENDLY_STRUCTURES;
use ark_server_abi::removal::MOVEMENT_BAD_FLOOR_PENETRATIONS;
use ark_server_abi::ue::gframe_counter;
use game_toolkit::call::{GameFn, fn_addr};
use game_toolkit::ptr::GamePtr;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// One stock frame.
const STEP_S: f64 = 1.0 / STOCK_HZ as f64;
/// A frame at least this long is a stock frame (30 Hz with jitter): one step, no accumulator.
const STOCK_FRAME_MIN_S: f64 = STEP_S * 0.9;

static ACC_S: AtomicU64 = AtomicU64::new(0);
static DUE: AtomicBool = AtomicBool::new(true);
/// Stock steps so far: the tag block walks players by it, as stock walks them by `FrameCounter`.
static STOCK_FRAMES: AtomicU64 = AtomicU64::new(0);
/// This frame's world delta (f32 bits), for the floor-penetration count.
static FRAME_DT: AtomicU32 = AtomicU32::new(0);

/// `(due, carry)`: whether this frame takes a stock step, and the world time carried to the next.
pub fn step_clock(carry: f64, dt: f64) -> (bool, f64) {
    if !dt.is_finite() || dt <= 0.0 {
        return (false, carry);
    }
    if dt >= STOCK_FRAME_MIN_S {
        return (true, 0.0);
    }
    let acc = carry + dt;
    if acc >= STEP_S { (true, (acc - STEP_S).min(STEP_S)) } else { (false, acc) }
}

#[inline]
fn active() -> bool {
    crate::active_gt_fast(BIT_STOCK_CADENCE)
}

/// Start of `AShooterGameMode::Tick` (lib.rs `game_mode_tick`), with the delta it is given.
pub(crate) fn begin_frame(delta: f32) {
    FRAME_DT.store(delta.to_bits(), Ordering::Relaxed);
    let (due, carry) = if active() { step_clock(f64::from_bits(ACC_S.load(Ordering::Relaxed)), delta as f64) } else { (true, 0.0) };
    ACC_S.store(carry.to_bits(), Ordering::Relaxed);
    DUE.store(due, Ordering::Relaxed);
    if due {
        STOCK_FRAMES.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether this frame is a stock step (always, with the cadence off). `CheckForRepopulation`'s
/// hook (platform.rs `fast_check_repopulation`) runs the next 50 harvested nodes only then.
#[inline]
pub(crate) fn step_due() -> bool {
    due()
}

#[inline]
fn due() -> bool {
    !active() || DUE.load(Ordering::Relaxed)
}

/// For housekeeping arkfix polls less often when idle (RCON listen socket, game session queues,
/// level streaming volumes): with the cadence on, it runs on every stock step, so never less often
/// than stock at 30 Hz; without it, every `stride`-th frame as before.
#[inline]
pub(crate) fn idle_poll_due(frame: u64, stride: u64) -> bool {
    if active() { DUE.load(Ordering::Relaxed) } else { frame.is_multiple_of(stride) }
}

// The destroy/zone block: replaces `cmp dword ptr [r14+0x668], 0` after a call (caller-saved
// registers dead, rsp call-aligned). Due: replay the compare and resume at its `je`. Not due: skip
// to the tag block, as if the block were not there this frame.
std::arch::global_asm!(
    ".global arkfix_cadence_destroy_stub",
    ".hidden arkfix_cadence_destroy_stub",
    "arkfix_cadence_destroy_stub:",
    "call {due}@PLT",
    "test al, al",
    "jz 2f",
    "cmp dword ptr [r14 + 0x668], 0",
    "jmp qword ptr [rip + 3f]",
    "2:",
    "jmp qword ptr [rip + 4f]",
    ".p2align 3",
    "3:",
    ".quad {resume}",
    "4:",
    ".quad {skip}",
    due = sym destroy_block_due,
    resume = const DESTROY_BLOCK_RESUME,
    skip = const DESTROY_BLOCK_SKIP,
);

// The tag block: replaces `cmp dword ptr [r13+0x5f8], 0` (r13 = world settings). `tag_block`
// returns 0 to run stock's block (cadence off) or 1 when it did the work itself or skipped it.
std::arch::global_asm!(
    ".global arkfix_cadence_tag_stub",
    ".hidden arkfix_cadence_tag_stub",
    "arkfix_cadence_tag_stub:",
    "mov rdi, r13",
    "call {tag}@PLT",
    "test al, al",
    "jnz 2f",
    "cmp dword ptr [r13 + 0x5f8], 0",
    "jmp qword ptr [rip + 3f]",
    "2:",
    "jmp qword ptr [rip + 4f]",
    ".p2align 3",
    "3:",
    ".quad {resume}",
    "4:",
    ".quad {end}",
    tag = sym tag_block,
    resume = const TAG_BLOCK_RESUME,
    end = const TAG_BLOCK_END,
);

unsafe extern "C" {
    fn arkfix_cadence_destroy_stub();
    fn arkfix_cadence_tag_stub();
}

extern "C" fn destroy_block_due() -> u8 {
    u8::from(due())
}

type ClassFn = extern "C" fn(usize) -> usize;
type IsAFn = extern "C" fn(usize, usize) -> bool;
type TagFn = extern "C" fn(usize);

extern "C" fn tag_block(ws: usize) -> u8 {
    if !active() {
        return 0;
    }
    if DUE.load(Ordering::Relaxed) {
        tag_one(ws, STOCK_FRAMES.load(Ordering::Relaxed));
    }
    1
}

/// Stock's tag block with the player picked by stock steps instead of frames: one stock frame tags
/// the character of player controller `step % players` (picking by `FrameCounter` on every 4th
/// frame would visit only every 4th player when the count divides evenly).
fn tag_one(ws: usize, step: u64) -> Option<()> {
    let list = GamePtr::<u8>::new(ws)?.read_at::<[usize; 2]>(WS_ACTOR_LISTS + ACTOR_LIST_PLAYER_CONTROLLERS * 16)?;
    let num = (list[1] & 0xffff_ffff) as i32;
    if num <= 0 {
        return None;
    }
    let ctrl = GamePtr::<u8>::new(list[0])?.read_at::<usize>((step % num as u64) as usize * 8)?;
    let ctrl = GamePtr::<u8>::new(ctrl)?;
    let class = |f: usize| GameFn::<ClassFn>::from_addr(f).map(|g| (g.as_fn())(SCRIPT_PACKAGE));
    let is_a = GameFn::<IsAFn>::from_addr(UOBJECT_IS_A)?.as_fn();
    if !is_a(ctrl.addr(), class(SHOOTER_PLAYER_CONTROLLER_CLASS)?) {
        return None;
    }
    let ch = GamePtr::<u8>::new(ctrl.read_at::<usize>(CONTROLLER_CHARACTER)?)?;
    if !is_a(ch.addr(), class(PRIMAL_CHARACTER_CLASS)?) {
        return None;
    }
    (GameFn::<TagFn>::from_addr(TAG_FRIENDLY_STRUCTURES)?.as_fn())(ch.addr());
    Some(())
}

/// What the count of one character's frames inside its floor stands at, in stock frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stuck {
    /// The count this left in the field.
    pub written: i32,
    /// Stock frames counted but not yet whole.
    pub frac: f32,
    /// `GFrameCounter` when last seen.
    pub seen: u64,
}

/// The count to leave in `BadFloorPenetrationCount` given the count found (`raw`: what this left
/// last time, plus one per frame stock's `PhysWalking` added since, or 0 after a walkable floor)
/// and the stock frames one frame is worth (`dt * 30`).
pub fn stock_count(raw: i32, prev: Option<Stuck>, per_frame: f32) -> (i32, Stuck) {
    let fresh = Stuck { written: raw, frac: 0.0, seen: 0 };
    let Some(p) = prev.filter(|p| raw > 0 && raw >= p.written && per_frame < STOCK_FRAME_MIN_S as f32 * STOCK_HZ) else {
        return (raw, fresh);
    };
    let total = p.frac + (raw - p.written) as f32 * per_frame;
    let whole = total.floor();
    let val = p.written + whole as i32;
    (val, Stuck { written: val, frac: total - whole, seen: 0 })
}

/// Entries not seen for this many frames are gone (unstuck without a further call, or destroyed).
const STUCK_STALE_FRAMES: u64 = 600;

thread_local! {
    static STUCK: RefCell<(HashMap<usize, Stuck>, u64)> = RefCell::new((HashMap::new(), 0));
}

/// `UShooterCharacterMovement::ResolvePenetrationImpl` entry (arkfix's removal tap, before the
/// witness reads the count): before stock compares the count with 10, keep it in stock frames.
pub(crate) fn on_penetration(movement: usize) {
    if !active() || !crate::gt_cell::is_game_thread() {
        return;
    }
    let Some(m) = GamePtr::<u8>::new(movement) else { return };
    let Some(raw) = m.read_at::<i32>(MOVEMENT_BAD_FLOOR_PENETRATIONS) else { return };
    let per_frame = f32::from_bits(FRAME_DT.load(Ordering::Relaxed)) * STOCK_HZ;
    let frame = gframe_counter();
    STUCK.with(|cell| {
        let (map, purged) = &mut *cell.borrow_mut();
        if frame.saturating_sub(*purged) > STUCK_STALE_FRAMES {
            map.retain(|_, s| frame.saturating_sub(s.seen) <= STUCK_STALE_FRAMES);
            *purged = frame;
        }
        let prev = map.get(&movement).copied().filter(|s| frame.saturating_sub(s.seen) <= STUCK_STALE_FRAMES);
        let (val, mut st) = stock_count(raw, prev, per_frame);
        st.seen = frame;
        map.insert(movement, st);
        if val != raw {
            m.write_at::<i32>(MOVEMENT_BAD_FLOOR_PENETRATIONS, val);
        }
    });
}

/// Installs the two block stubs; they check the bytes they replace.
pub(crate) fn install() -> u32 {
    let mut n = 0;
    let stubs: [(&str, usize, &[u8], usize); 2] = [
        ("structure destroy + zone update block", DESTROY_BLOCK_SITE, &DESTROY_BLOCK_BYTES, fn_addr(arkfix_cadence_destroy_stub as unsafe extern "C" fn())),
        ("friendly-structure tag block", TAG_BLOCK_SITE, &TAG_BLOCK_BYTES, fn_addr(arkfix_cadence_tag_stub as unsafe extern "C" fn())),
    ];
    for (name, site, bytes, stub) in stubs {
        match unsafe { attach_hook_replace(site, bytes, stub) } {
            Ok(()) => n += 1,
            Err(e) => eprintln!("arkfix: stock cadence: {name} not hooked: {e}"),
        }
    }
    eprintln!("arkfix: stock cadence: {n}/2 game-mode blocks at {STOCK_HZ} Hz per world second (repopulation via its hook, floor penetration via the removal tap)");
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(hz: f64, secs: f64) -> u32 {
        let (mut carry, mut n) = (0.0, 0);
        for _ in 0..(hz * secs).round() as u32 {
            let (due, c) = step_clock(carry, 1.0 / hz);
            carry = c;
            n += u32::from(due);
        }
        n
    }

    #[test]
    fn a_world_second_is_30_steps_at_any_tick_rate_above_30() {
        assert_eq!(steps(30.0, 10.0), 300);
        for hz in [40.0, 60.0, 64.0, 90.0, 118.0, 120.0, 144.0] {
            let n = steps(hz, 10.0);
            assert!((299..=300).contains(&n), "{hz} Hz: {n} steps in 10 s");
        }
    }

    #[test]
    fn below_30_hz_every_frame_steps_like_stock_on_a_slow_box() {
        assert_eq!(steps(20.0, 10.0), 200);
        // 30 Hz with jitter: every frame is stock's own frame.
        assert_eq!(step_clock(0.0, 0.031), (true, 0.0));
        // A hitch carries at most one extra step.
        let (due, carry) = step_clock(0.0, 0.02);
        assert!(!due);
        assert!(step_clock(carry, 0.2).0);
    }

    /// Calls of `ResolvePenetrationImpl` on consecutive stuck frames until stock destroys (count > 10).
    fn frames_to_destroy(per_frame: f32) -> u32 {
        let (mut field, mut prev) = (0, None);
        for call in 1..=10_000 {
            let (val, st) = stock_count(field, prev, per_frame);
            if val > ark_server_abi::removal::BAD_FLOOR_PENETRATION_LIMIT {
                return call;
            }
            prev = Some(st);
            field = val + 1; // PhysWalking adds one after the call
        }
        u32::MAX
    }

    #[test]
    fn stuck_in_floor_takes_the_same_world_time_at_120_hz_as_stock_at_30() {
        let stock = frames_to_destroy(1.0);
        assert_eq!(stock, 12);
        let at120 = frames_to_destroy(0.25);
        assert_eq!(at120, 45);
        // Same stuck time: 11 stock frames before the destroying one, 44 at 120 Hz.
        assert!(((stock - 1) as f32 / 30.0 - (at120 - 1) as f32 / 120.0).abs() < 1e-6);
        let at64 = frames_to_destroy(30.0 / 64.0);
        assert!(((at64 - 1) as f32 / 64.0 - 11.0 / 30.0).abs() < 1.0 / 64.0, "{at64}");
    }

    #[test]
    fn a_walkable_floor_resets_and_an_unseen_count_is_kept() {
        let (v, st) = stock_count(0, Some(Stuck { written: 7, frac: 0.5, seen: 0 }), 0.25);
        assert_eq!((v, st.written, st.frac), (0, 0, 0.0));
        // Counting before the cadence watched (bit switched on mid-stuck): left as is.
        assert_eq!(stock_count(5, None, 0.25).0, 5);
        // Called twice in one frame: no new frame, no change.
        let st = Stuck { written: 3, frac: 0.75, seen: 0 };
        assert_eq!(stock_count(3, Some(st), 0.25), (3, Stuck { written: 3, frac: 0.75, seen: 0 }));
    }
}
