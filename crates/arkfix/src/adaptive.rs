//! Observation-driven continuous adaptive tick engine (`BIT_ADAPTIVE_TICK`).
//!
//! Replaces ARK's binary 120 Hz / 0 Hz stasis cliff with a general, class-agnostic
//! observation model that preserves exact elapsed `DeltaSeconds` on every tick:
//! - Players, controllers, game mode/state, world settings, day cycle, projectiles,
//!   buffs, level script actors, and actors without a world position ALWAYS tick at
//!   full rate (`stride = 1`, 120 Hz).
//! - Any actor within `150 m` of ANY player/viewer ALWAYS ticks at full rate (`stride = 1`,
//!   120 Hz): the combat range livemods' netrate keeps at high replication rate with
//!   animated server hitboxes, so a ranged shot meets the same pose the player sees.
//! - Any actor marked `bPendingNetUpdate` immediately ticks at full rate (`stride = 1`).
//! - Between `150 m` and `240 m` (ARK's stasis range), tick rate steps down (`60 / 30 / 15 Hz`)
//!   by distance, velocity, acceleration, and movement mode, accumulating exact `DeltaSeconds`
//!   so movement, timers, health/food/torpor, breeding, and cooldowns advance identically.
//! - Beyond `240 m` (escaped-stasis actors such as hive queens, distant supply crates, or
//!   world actors when nobody is near), actors continue running at `5 Hz` (`stride = 24`,
//!   `dt <= 0.25 s`) so the world stays alive without burning 120 Hz CPU for nobody.
//! - Matinees stay at full rate: one with a manager steps by the manager's frame time, not
//!   by an accumulated one, so a skipped frame would be lost time.
//!
//! Performance: uses flat power-of-two multiplicative-hash tables (1 `imul` cycle vs
//! SipHash) and caches `stride` between executions so skipped ticks do zero viewer loops
//! and zero reflection/property reads (~2 ns/skip).

use crate::{FVector, active_viewer_positions, actor_location, fname_eq_ascii, gframe_counter};

// Linux offsets, each read off the Linux server's own code (`pdbscan server linux ... --disasm`):
// Velocity and Acceleration from `UCharacterMovementComponent::CalcVelocity` (`0x25767c0`;
// Acceleration did not move with the -8 shift the fields before it took), MovementMode from
// `IsFalling` (`0x2576710`), TargetingTeam from `AActor::ChangeActorTeam` (`0x2525b50`),
// bPendingNetUpdate (`+0x88` bit 8) from `UNetDriver::ServerReplicateActors`'s clear, the
// cached owner from `UActorComponent::GetOwner` (`0x2519f00`).
pub const MOVE_VELOCITY_OFF: usize = 0xdc;
pub const MOVE_MODE_OFF: usize = 0x178;
pub const MOVE_ACCEL_OFF: usize = 0x2d4;
pub const ACTOR_TEAM_OFF: usize = 0x210;
pub const ACTOR_NET_DIRTY_BYTE: usize = 0x89;
pub const COMP_HAS_CACHED_OWNER_OFF: usize = 0xb0;
pub const COMP_CACHED_OWNER_OFF: usize = 0xb8;
pub const OBJ_OUTER_OFF: usize = 0x20;
pub const WILD_TEAM_MAX: i32 = 50_000;

/// Distance tiers (cm). Full rate matches `livemods::netrate::DEFAULT_RADIUS_CM` (150 m).
pub const FULL_RATE_DIST_CM: f32 = 15_000.0;
pub const MID_DIST_CM: f32 = 20_000.0;
pub const FAR_DIST_CM: f32 = 24_000.0;

/// Maximum accumulated `DeltaSeconds` passed in a single tick so physics/BP never overshoot.
pub const MAX_ACCUM_DT: f32 = 0.20;
pub const MAX_SINGLE_DT: f32 = 0.25;

const CLASS_FULL_RATE: u8 = 1 << 0;
const CLASS_MOVE_COMP: u8 = 1 << 1;
const CLASS_CHAR_MOVE: u8 = 1 << 2;
const CLASS_ACTOR: u8 = 1 << 3;

/// The actor a component belongs to, as `UActorComponent::GetOwner` finds it: the cached
/// owner once the engine has resolved it, else the Outer only when that Outer is an actor.
/// A component whose Outer is something else (another component, a level, a package) has
/// no actor to read a position from, so it is left at full rate rather than read as one.
#[inline]
pub fn component_owner(has_cached: bool, cached: usize, outer: usize, outer_is_actor: bool) -> Option<usize> {
    if has_cached {
        return (cached >= 0x10000).then_some(cached);
    }
    (outer >= 0x10000 && outer_is_actor).then_some(outer)
}

/// Input state describing how observable/active one tick target is right now.
#[derive(Clone, Copy, Debug)]
pub struct TickObs {
    pub dist_cm: f32,
    pub speed_sq: f32,
    pub accel_sq: f32,
    pub net_dirty: bool,
    pub is_walking_or_idle: bool,
    pub is_player_team: bool,
}

/// Pure policy function: returns tick stride (`1` = every tick, `4` = 1/4 ticks, etc.).
#[inline]
pub fn compute_stride(obs: &TickObs) -> u16 {
    if obs.net_dirty || obs.dist_cm < FULL_RATE_DIST_CM {
        return 1;
    }
    let active_motion = obs.speed_sq > 25.0 || obs.accel_sq > 1.0 || !obs.is_walking_or_idle;
    if obs.is_player_team && obs.dist_cm < MID_DIST_CM {
        return if active_motion { 1 } else { 4 };
    }
    if obs.dist_cm < MID_DIST_CM {
        return if active_motion { 2 } else { 4 };
    }
    if obs.dist_cm < FAR_DIST_CM {
        return if active_motion { 4 } else { 8 };
    }
    24
}

#[inline]
fn fast_hash(k: usize) -> usize {
    (k >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32
}

/// Zero-SipHash open-addressing table for `UClass* -> u8` bitflags.
struct ClassFlagTable {
    keys: Vec<usize>,
    vals: Vec<u8>,
    mask: usize,
    len: usize,
}

impl ClassFlagTable {
    fn new(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two().max(256);
        Self { keys: vec![0; cap], vals: vec![0; cap], mask: cap - 1, len: 0 }
    }

    #[inline]
    fn get(&self, k: usize) -> Option<u8> {
        let mut idx = fast_hash(k) & self.mask;
        loop {
            let cur = self.keys[idx];
            if cur == k {
                return Some(self.vals[idx]);
            }
            if cur == 0 {
                return None;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    fn insert(&mut self, k: usize, v: u8) {
        if self.len * 2 >= self.keys.len() {
            self.grow();
        }
        let mut idx = fast_hash(k) & self.mask;
        loop {
            let cur = self.keys[idx];
            if cur == 0 {
                self.keys[idx] = k;
                self.vals[idx] = v;
                self.len += 1;
                return;
            }
            if cur == k {
                self.vals[idx] = v;
                return;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn grow(&mut self) {
        let new_cap = self.keys.len() * 2;
        let mut next = Self::new(new_cap);
        for i in 0..self.keys.len() {
            let k = self.keys[i];
            if k != 0 {
                next.insert(k, self.vals[i]);
            }
        }
        *self = next;
    }
}

#[derive(Clone, Copy, Default)]
struct AccumSlot {
    tf: usize,
    accum_dt: f32,
    skipped: u16,
    cached_stride: u16,
    last_frame: u64,
}

/// Decision returned by `AccumTable::fast_skip_or_run`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TickAction {
    Skip,
    Run(f32),
}

/// Zero-SipHash open-addressing accumulator table with cached-stride fast skip.
pub struct AccumTable {
    slots: Vec<AccumSlot>,
    mask: usize,
    len: usize,
    last_sweep_frame: u64,
    pub total_skipped: u64,
    pub total_ran: u64,
}

impl AccumTable {
    pub fn new() -> Self {
        let cap = 4096;
        Self {
            slots: vec![AccumSlot::default(); cap],
            mask: cap - 1,
            len: 0,
            last_sweep_frame: 0,
            total_skipped: 0,
            total_ran: 0,
        }
    }

    #[inline]
    fn find_slot(&self, tf: usize) -> Option<usize> {
        let mut idx = fast_hash(tf) & self.mask;
        loop {
            let cur = self.slots[idx].tf;
            if cur == tf {
                return Some(idx);
            }
            if cur == 0 {
                return None;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[inline]
    fn get_or_insert_slot(&mut self, tf: usize) -> usize {
        if self.len * 2 >= self.slots.len() {
            self.rehash(self.slots.len() * 2);
        }
        let mut idx = fast_hash(tf) & self.mask;
        loop {
            let cur = self.slots[idx].tf;
            if cur == tf {
                return idx;
            }
            if cur == 0 {
                self.slots[idx] = AccumSlot { tf, accum_dt: 0.0, skipped: 0, cached_stride: 1, last_frame: 0 };
                self.len += 1;
                return idx;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn rehash(&mut self, new_cap: usize) {
        let cap = new_cap.next_power_of_two().max(4096);
        let mut new_slots = vec![AccumSlot::default(); cap];
        let new_mask = cap - 1;
        let mut new_len = 0usize;
        for s in &self.slots {
            if s.tf != 0 {
                let mut idx = fast_hash(s.tf) & new_mask;
                while new_slots[idx].tf != 0 {
                    idx = (idx + 1) & new_mask;
                }
                new_slots[idx] = *s;
                new_len += 1;
            }
        }
        self.slots = new_slots;
        self.mask = new_mask;
        self.len = new_len;
    }

    #[cold]
    fn sweep(&mut self, frame: u64) {
        self.last_sweep_frame = frame;
        let cap = self.slots.len();
        let old = std::mem::replace(&mut self.slots, vec![AccumSlot::default(); cap]);
        self.len = 0;
        let mask = self.mask;
        for s in old {
            if s.tf != 0 && frame.wrapping_sub(s.last_frame) < 4096 {
                let mut idx = fast_hash(s.tf) & mask;
                while self.slots[idx].tf != 0 {
                    idx = (idx + 1) & mask;
                }
                self.slots[idx] = s;
                self.len += 1;
            }
        }
    }

    /// Ultra-fast check before reading any actor/viewer state: if `tf` is in the middle
    /// of a cached `stride > 1` skip interval and `accum_dt + delta < MAX_ACCUM_DT`,
    /// skip immediately in ~2 ns with zero viewer loops and zero property reads.
    #[inline]
    pub fn try_fast_skip(&mut self, tf: usize, delta: f32, frame: u64) -> bool {
        if let Some(idx) = self.find_slot(tf) {
            let s = &mut self.slots[idx];
            if s.cached_stride > 1 {
                let next_skipped = s.skipped.saturating_add(1);
                let next_dt = s.accum_dt + delta;
                if next_skipped < s.cached_stride && next_dt < MAX_ACCUM_DT {
                    s.skipped = next_skipped;
                    s.accum_dt = next_dt;
                    s.last_frame = frame;
                    self.total_skipped += 1;
                    return true;
                }
            }
        }
        false
    }

    /// Full step when `try_fast_skip` did not skip: updates `cached_stride` and either
    /// starts a new skip interval or returns `TickAction::Run(accumulated_dt)`.
    #[inline]
    pub fn step(&mut self, tf: usize, delta: f32, stride: u16, frame: u64) -> TickAction {
        if frame.wrapping_sub(self.last_sweep_frame) >= 4096 {
            self.sweep(frame);
        }
        if stride <= 1 {
            self.total_ran += 1;
            if let Some(idx) = self.find_slot(tf) {
                let s = &mut self.slots[idx];
                let total = (s.accum_dt + delta).min(MAX_SINGLE_DT);
                s.accum_dt = 0.0;
                s.skipped = 0;
                s.cached_stride = 1;
                s.last_frame = frame;
                return TickAction::Run(total);
            }
            return TickAction::Run(delta);
        }
        let idx = self.get_or_insert_slot(tf);
        let s = &mut self.slots[idx];
        s.last_frame = frame;
        let next_dt = s.accum_dt + delta;
        let next_skipped = s.skipped.saturating_add(1);
        let phase_hit = ((frame.wrapping_add((tf >> 4) as u64)) % (stride as u64)) == 0;
        let due = next_skipped >= stride
            || next_dt >= MAX_ACCUM_DT
            || (s.skipped > 0 && phase_hit && next_skipped >= (stride / 2).max(1));
        if due {
            s.accum_dt = 0.0;
            s.skipped = 0;
            s.cached_stride = stride;
            self.total_ran += 1;
            TickAction::Run(next_dt.min(MAX_SINGLE_DT))
        } else {
            s.accum_dt = next_dt;
            s.skipped = next_skipped;
            s.cached_stride = stride;
            self.total_skipped += 1;
            TickAction::Skip
        }
    }
}

/// Cached snapshot of active viewer positions + single-lookup class bitflags.
pub struct AdaptiveState {
    cached_frame: u64,
    viewers: Vec<FVector>,
    class_flags: ClassFlagTable,
    pub accum: AccumTable,
}

impl AdaptiveState {
    pub fn new() -> Self {
        Self {
            cached_frame: u64::MAX,
            viewers: Vec::with_capacity(64),
            class_flags: ClassFlagTable::new(1024),
            accum: AccumTable::new(),
        }
    }

    #[inline]
    fn refresh_viewers(&mut self, frame: u64) {
        if self.cached_frame != frame {
            self.cached_frame = frame;
            self.viewers = active_viewer_positions();
        }
    }

    #[inline]
    fn nearest_viewer_xy_cm(&self, at: FVector) -> f32 {
        if self.viewers.is_empty() {
            return f32::INFINITY;
        }
        let mut best_sq = f32::INFINITY;
        for v in &self.viewers {
            let dx = at.x - v.x;
            let dy = at.y - v.y;
            let d2 = dx * dx + dy * dy;
            if d2 < best_sq {
                best_sq = d2;
            }
        }
        best_sq.sqrt()
    }

    #[inline]
    fn get_class_flags(&mut self, obj: usize) -> u8 {
        if obj < 0x10000 {
            return CLASS_FULL_RATE;
        }
        let cls = unsafe { *((obj + 0x10) as *const usize) };
        if cls < 0x10000 {
            return CLASS_FULL_RATE;
        }
        if let Some(f) = self.class_flags.get(cls) {
            return f;
        }
        self.compute_class_flags(cls)
    }

    #[cold]
    fn compute_class_flags(&mut self, cls: usize) -> u8 {
        let mut cur = cls;
        let mut flags = 0u8;
        for _ in 0..32 {
            if cur < 0x10000 {
                break;
            }
            let name_idx = unsafe { *((cur + 0x18) as *const i32) };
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
                || fname_eq_ascii(name_idx, b"PrimalBuff")
                || fname_eq_ascii(name_idx, b"LevelScriptActor")
                // A Matinee with a manager only queues itself on the frames it ticks and
                // the manager steps it by that one frame's time (AMatineeActor::Tick), so a
                // skipped frame is time lost: the day cycle ran 5.8x slow on arch2.
                || fname_eq_ascii(name_idx, b"MatineeActor")
                || fname_eq_ascii(name_idx, b"MatineeActorManager")
            {
                flags |= CLASS_FULL_RATE;
            }
            if fname_eq_ascii(name_idx, b"Actor") {
                flags |= CLASS_ACTOR;
            }
            if fname_eq_ascii(name_idx, b"MovementComponent") {
                flags |= CLASS_MOVE_COMP;
            }
            if fname_eq_ascii(name_idx, b"CharacterMovementComponent") {
                flags |= CLASS_CHAR_MOVE | CLASS_MOVE_COMP;
            }
            cur = unsafe { *((cur + 0x30) as *const usize) };
        }
        self.class_flags.insert(cls, flags);
        flags
    }

    /// Evaluates one `FActorTickFunction` on the game thread.
    #[inline]
    pub unsafe fn eval_actor_tick(&mut self, tf: usize, actor: usize, delta: f32) -> TickAction {
        let frame = gframe_counter();
        if self.accum.try_fast_skip(tf, delta, frame) {
            return TickAction::Skip;
        }
        if (self.get_class_flags(actor) & CLASS_FULL_RATE) != 0 {
            return TickAction::Run(delta);
        }
        let Some(at) = actor_location(actor) else {
            return TickAction::Run(delta);
        };
        self.refresh_viewers(frame);
        let dist_cm = self.nearest_viewer_xy_cm(at);
        let net_dirty = (unsafe { *((actor + ACTOR_NET_DIRTY_BYTE) as *const u8) } & 1) != 0;
        let team = unsafe { *((actor + ACTOR_TEAM_OFF) as *const i32) };
        let obs = TickObs {
            dist_cm,
            speed_sq: 0.0,
            accel_sq: 0.0,
            net_dirty,
            is_walking_or_idle: true,
            is_player_team: team >= WILD_TEAM_MAX,
        };
        let stride = compute_stride(&obs);
        self.accum.step(tf, delta, stride, frame)
    }

    /// Evaluates one `FActorComponentTickFunction` on the game thread.
    #[inline]
    pub unsafe fn eval_comp_tick(&mut self, tf: usize, comp: usize, delta: f32) -> TickAction {
        let frame = gframe_counter();
        if self.accum.try_fast_skip(tf, delta, frame) {
            return TickAction::Skip;
        }
        let has_cached = (unsafe { *((comp + COMP_HAS_CACHED_OWNER_OFF) as *const u8) } & 1) != 0;
        let cached = unsafe { *((comp + COMP_CACHED_OWNER_OFF) as *const usize) };
        let outer = unsafe { *((comp + OBJ_OUTER_OFF) as *const usize) };
        let outer_is_actor = !has_cached && outer >= 0x10000 && (self.get_class_flags(outer) & CLASS_ACTOR) != 0;
        let Some(actor) = component_owner(has_cached, cached, outer, outer_is_actor) else {
            return TickAction::Run(delta);
        };
        if (self.get_class_flags(actor) & CLASS_FULL_RATE) != 0 {
            return TickAction::Run(delta);
        }
        let Some(at) = actor_location(actor) else {
            return TickAction::Run(delta);
        };
        self.refresh_viewers(frame);
        let dist_cm = self.nearest_viewer_xy_cm(at);
        let net_dirty = (unsafe { *((actor + ACTOR_NET_DIRTY_BYTE) as *const u8) } & 1) != 0;
        let team = unsafe { *((actor + ACTOR_TEAM_OFF) as *const i32) };
        let cflags = self.get_class_flags(comp);
        let (speed_sq, accel_sq, is_walking_or_idle) = if (cflags & CLASS_MOVE_COMP) != 0 {
            let v = unsafe { *((comp + MOVE_VELOCITY_OFF) as *const [f32; 3]) };
            let sp2 = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
            if (cflags & CLASS_CHAR_MOVE) != 0 {
                let a = unsafe { *((comp + MOVE_ACCEL_OFF) as *const [f32; 3]) };
                let ac2 = a[0] * a[0] + a[1] * a[1] + a[2] * a[2];
                let mode = unsafe { *((comp + MOVE_MODE_OFF) as *const u8) };
                (sp2, ac2, mode <= 1)
            } else {
                (sp2, 0.0, true)
            }
        } else {
            (0.0, 0.0, true)
        };
        let obs = TickObs {
            dist_cm,
            speed_sq,
            accel_sq,
            net_dirty,
            is_walking_or_idle,
            is_player_team: team >= WILD_TEAM_MAX,
        };
        let stride = compute_stride(&obs);
        self.accum.step(tf, delta, stride, frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(dist_m: f32, speed: f32, accel: f32, net_dirty: bool, walking: bool, player_team: bool) -> TickObs {
        TickObs {
            dist_cm: dist_m * 100.0,
            speed_sq: speed * speed,
            accel_sq: accel * accel,
            net_dirty,
            is_walking_or_idle: walking,
            is_player_team: player_team,
        }
    }

    #[test]
    fn close_or_net_dirty_always_full_rate() {
        assert_eq!(compute_stride(&obs(0.0, 0.0, 0.0, false, true, false)), 1);
        assert_eq!(compute_stride(&obs(149.9, 0.0, 0.0, false, true, false)), 1);
        assert_eq!(compute_stride(&obs(500.0, 0.0, 0.0, true, true, false)), 1);
        assert_eq!(compute_stride(&obs(170.0, 200.0, 0.0, false, true, true)), 1);
    }

    #[test]
    fn distance_and_motion_tiers_scale_smoothly() {
        assert_eq!(compute_stride(&obs(175.0, 100.0, 0.0, false, true, false)), 2);
        assert_eq!(compute_stride(&obs(175.0, 0.0, 0.0, false, true, false)), 4);
        assert_eq!(compute_stride(&obs(220.0, 100.0, 0.0, false, true, false)), 4);
        assert_eq!(compute_stride(&obs(220.0, 0.0, 0.0, false, true, false)), 8);
        assert_eq!(compute_stride(&obs(250.0, 0.0, 0.0, false, true, false)), 24);
        assert_eq!(compute_stride(&obs(f32::INFINITY, 0.0, 0.0, false, true, false)), 24);
    }

    #[test]
    fn fast_skip_and_accumulator_conserve_exact_elapsed_time() {
        let mut tbl = AccumTable::new();
        let dt = 1.0 / 120.0;
        let mut integrated = 0.0f32;
        let mut ran = 0u32;
        let mut fast_skips = 0u32;
        for f in 1..=1200u64 {
            let stride = if f < 300 { 24 } else if f < 600 { 8 } else if f == 600 { 1 } else { 4 };
            if tbl.try_fast_skip(0x1000, dt, f) {
                fast_skips += 1;
                continue;
            }
            if let TickAction::Run(d) = tbl.step(0x1000, dt, stride, f) {
                assert!(d <= MAX_SINGLE_DT + 1e-6, "single tick dt {d} exceeded cap");
                integrated += d;
                ran += 1;
            }
        }
        if let TickAction::Run(d) = tbl.step(0x1000, dt, 1, 1201) {
            integrated += d;
        }
        let expected = 1201.0 * dt;
        assert!((integrated - expected).abs() < 1e-3, "integrated={integrated} expected={expected}");
        assert!(ran < 250, "expected <250 runs out of 1200 frames, got {ran}");
        assert!(fast_skips > 800, "expected >800 fast skips, got {fast_skips}");
    }

    #[test]
    fn stale_entries_are_swept() {
        let mut tbl = AccumTable::new();
        assert_eq!(tbl.step(0x2000, 1.0 / 120.0, 24, 1), TickAction::Skip);
        assert_eq!(tbl.len, 1);
        let _ = tbl.step(0x3000, 1.0 / 120.0, 24, 5000);
        assert!(tbl.find_slot(0x2000).is_none());
        assert_eq!(tbl.len, 1);
    }

    #[test]
    fn component_owner_follows_get_owner_not_raw_outer() {
        // The engine's own cached owner wins, even when the Outer is something else.
        assert_eq!(component_owner(true, 0x7000_0000, 0x6000_0000, false), Some(0x7000_0000));
        // Cached as "no owner": nothing to read a position from.
        assert_eq!(component_owner(true, 0, 0x6000_0000, true), None);
        // Not cached yet: the Outer only counts when it is an actor. Before this, a
        // component outered to a non-actor had that object read as an AActor.
        assert_eq!(component_owner(false, 0, 0x6000_0000, true), Some(0x6000_0000));
        assert_eq!(component_owner(false, 0, 0x6000_0000, false), None);
        assert_eq!(component_owner(false, 0, 0, true), None);
    }

    #[test]
    fn class_flag_table_grows_and_preserves_entries() {
        let mut t = ClassFlagTable::new(256);
        for i in 1..=600usize {
            t.insert(i * 16, (i & 7) as u8);
        }
        for i in 1..=600usize {
            assert_eq!(t.get(i * 16), Some((i & 7) as u8));
        }
    }
}
