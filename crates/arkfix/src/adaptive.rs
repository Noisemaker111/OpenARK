//! Observation-driven continuous adaptive tick engine (`BIT_ADAPTIVE_TICK`) preserving exact DeltaSeconds.
use crate::{
    BIT_ADAPTIVE_LEVEL_BP, BIT_ADAPTIVE_MATINEE, BIT_STATIONARY_DINO_ACTOR, BIT_STATIONARY_MOVE, BIT_WAVE18_OPT,
    BIT_WAVE20_OPT, BIT_WAVE21_OPT, BIT_WAVE25_OPT, active_gt_fast,
};
use ark_server_abi::hash::{FastPtrMap, fast_hash};
use ark_server_abi::offsets::{
    ACTOR_INSTIGATOR, ACTOR_NET_DIRTY_BYTE, ACTOR_OWNER, ACTOR_STASIS_BIT, ACTOR_STASIS_OFF, ACTOR_TEAM,
    CHAR_MOVEMENT_COMP, COMBAT_RADIUS_CM, COMP_CACHED_OWNER, COMP_HAS_CACHED_OWNER, CONTROLLER_PAWN,
    MATINEE_ACTOR_MANAGER_PTR, MOVE_ACCEL, MOVE_MODE, MOVE_PENDING_FORCE, MOVE_PENDING_IMPULSE,
    MOVE_PENDING_LAUNCH, MOVE_VELOCITY, OBJ_CLASS, OBJ_NAME, OBJ_OUTER, STRUCT_SUPER, WILD_TEAM_MAX,
};
use ark_server_abi::reflect::fname_eq_ascii;
use ark_server_abi::ue::{FVector, gframe_counter, is_canonical_ptr};
use ark_server_abi::world::actor_root_location;

pub const FULL_RATE_DIST_CM: f32 = COMBAT_RADIUS_CM;
pub const MID_DIST_CM: f32 = 20_000.0;
pub const FAR_DIST_CM: f32 = 24_000.0;
/// Within 15 m of a player, wild stationary movement still runs at full 120 Hz.
pub const STATIONARY_WILD_NEAR_CM: f32 = 1_500.0;
/// Within 30 m of a player, tamed/player-team stationary movement still runs at full 120 Hz.
pub const STATIONARY_TAME_NEAR_CM: f32 = 3_000.0;
/// Within 50 m of a player, stationary wild dino Actor::Tick still runs at full 120 Hz.
pub const STATIONARY_ACTOR_NEAR_CM: f32 = 5_000.0;

pub const MAX_ACCUM_DT: f32 = 0.20;
pub const MAX_SINGLE_DT: f32 = 0.25;
/// Single stock-30Hz step cap for provably stationary / buried-idle wild `CharacterMovementComponent`s
/// (`vel~0, accel~0, no force/impulse/launch`): avoids 4-8x wasted `PhysWalking`/`PhysFalling` substeps.
pub const STATIONARY_MOVE_MAX_DT: f32 = 1.0 / 30.0;

const CLASS_FULL_RATE: u16 = 1 << 0;
const CLASS_MOVE_COMP: u16 = 1 << 1;
const CLASS_CHAR_MOVE: u16 = 1 << 2;
const CLASS_ACTOR: u16 = 1 << 3;
const CLASS_MATINEE: u16 = 1 << 4;
const CLASS_LEVEL_BP: u16 = 1 << 5;
const CLASS_CHARACTER: u16 = 1 << 6;
const CLASS_BUFF: u16 = 1 << 7;
const CLASS_AI_CTRL: u16 = 1 << 8;
const CLASS_SKEL_MESH: u16 = 1 << 9;

/// Stride for empty/distant sublevel `LevelScriptActor` Blueprints (120 Hz -> 15 Hz with exact dt).
pub const LEVEL_BP_STRIDE: u16 = 8;

/// Resolves the actor a component belongs to, matching `UActorComponent::GetOwner` (0x2519f00).
#[inline]
pub fn component_owner(has_cached: bool, cached: usize, outer: usize, outer_is_actor: bool) -> Option<usize> {
    if has_cached {
        return (cached >= 0x10000).then_some(cached);
    }
    (outer >= 0x10000 && outer_is_actor).then_some(outer)
}

#[derive(Clone, Copy, Debug)]
pub struct TickObs {
    pub dist_cm: f32,
    pub speed_sq: f32,
    pub accel_sq: f32,
    pub net_dirty: bool,
    pub is_walking_or_idle: bool,
    pub is_player_team: bool,
}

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
pub fn compute_stationary_move_stride(dist_cm: f32, is_player_team: bool) -> u16 {
    let near = if is_player_team { STATIONARY_TAME_NEAR_CM } else { STATIONARY_WILD_NEAR_CM };
    if dist_cm < near {
        return 1;
    }
    if dist_cm < FULL_RATE_DIST_CM {
        return 8; // 15 Hz with per-frame 0-latency live wake check
    }
    if dist_cm < MID_DIST_CM {
        return 12;
    }
    if dist_cm < FAR_DIST_CM {
        return 16;
    }
    24
}

#[inline]
pub fn compute_stationary_actor_stride(dist_cm: f32, is_player_team: bool) -> u16 {
    if is_player_team || dist_cm < STATIONARY_ACTOR_NEAR_CM {
        return 1;
    }
    if dist_cm < FULL_RATE_DIST_CM {
        return 8; // 15 Hz with per-frame 0-latency live wake check
    }
    if dist_cm < MID_DIST_CM {
        return 12;
    }
    if dist_cm < FAR_DIST_CM {
        return 16;
    }
    24
}

/// Wave 18: ambient unmanaged `MatineeActor` stride (15 Hz near, 5 Hz far; exact accumulated dt).
#[inline]
pub fn compute_unmanaged_matinee_stride(dist_cm: f32) -> u16 {
    if dist_cm < FULL_RATE_DIST_CM { 8 } else { 24 }
}

/// Wave 18: wild dino `AAIController` / `UBehaviorTreeComponent` stride. Stock ARK runs all AI at
/// 30 Hz; we run <30 m at 60 Hz (2x stock), 30-150 m at stock 30 Hz, 150-200 m at 10 Hz, >200 m at 5 Hz.
#[inline]
pub fn compute_wild_ai_stride(dist_cm: f32) -> u16 {
    if dist_cm < 3_000.0 {
        2
    } else if dist_cm < FULL_RATE_DIST_CM {
        4
    } else if dist_cm < MID_DIST_CM {
        12
    } else {
        24
    }
}

/// Wave 18: wild dino `Actor::Tick` (hunger/torpor/status timers, not movement) stride.
/// <30 m: 120 Hz, 30-60 m: 60 Hz (2x stock), 60-150 m: stock 30 Hz, 150-200 m: 10 Hz, >200 m: 5 Hz.
#[inline]
pub fn compute_wild_actor_stride(dist_cm: f32) -> u16 {
    if dist_cm < 3_000.0 {
        1
    } else if dist_cm < 6_000.0 {
        2
    } else if dist_cm < FULL_RATE_DIST_CM {
        4
    } else if dist_cm < MID_DIST_CM {
        12
    } else {
        24
    }
}

/// Wave 18: wild dino `ShooterCharacterMovement` stride.
/// <50 m: full 120 Hz; 50-150 m: 60 Hz (2x stock, halves PhysX sweeps); 150-200 m: 20 Hz (exact
/// 0.05s `MaxSimulationTimeStep` -> zero wasted substeps); >=200 m: 10 Hz moving / 5 Hz idle.
/// Distant buried/stationary dinos (`buried_idle_far`: >=150 m, vel~0, accel~0 even if `MOVE_Falling`)
/// step at 5 Hz (fixes buried Purlovia 60 Hz falling-sweep burn).
#[inline]
pub fn compute_wild_move_stride(dist_cm: f32, active_motion: bool, buried_idle_far: bool) -> u16 {
    if buried_idle_far && dist_cm >= FULL_RATE_DIST_CM {
        return 24;
    }
    if dist_cm < 5_000.0 {
        1
    } else if dist_cm < FULL_RATE_DIST_CM {
        2
    } else if dist_cm < MID_DIST_CM {
        if active_motion { 6 } else { 12 }
    } else if active_motion {
        12
    } else {
        24
    }
}

/// Wave 21: wild dino `USkeletalMeshComponent` stride on a headless dedicated server.
/// Stock ARK ticks all skeletal meshes at 30 Hz. We keep <30 m (close combat) at 60 Hz (2x stock),
/// 30-150 m at exact stock 30 Hz (matching `netrate` animated hitboxes), 150-200 m at 10 Hz, >200 m at 5 Hz.
#[inline]
pub fn compute_wild_skel_stride(dist_cm: f32) -> u16 {
    if dist_cm < 3_000.0 {
        2
    } else if dist_cm < FULL_RATE_DIST_CM {
        4
    } else if dist_cm < MID_DIST_CM {
        12
    } else {
        24
    }
}

/// Wave 25: `accum_dt` cap per stride so stasised wild buffs (`stride=120`) and far ambient
/// wild actors (`stride=60`) actually achieve 1-2 Hz instead of being clamped to 5 Hz by `0.20 s`.
#[inline(always)]
pub fn accum_cap_for_stride(stride: u16) -> f32 {
    if stride >= 60 { 1.0 } else { MAX_ACCUM_DT }
}

/// Wave 21/25: wild dino `APrimalBuff` stride (e.g. `Buff_PurloviaBury_C`, `Buff_TekStrider_*`,
/// `Buff_RestingDino_LionfishLion_C`). When the host dino is in stasis (Wave 25), paces to 1 Hz;
/// otherwise <50 m: 60 Hz (2x stock), 50-150 m: stock 30 Hz, 150-200 m: 15 Hz, >200 m: 5 Hz.
#[inline]
pub fn compute_wild_buff_stride_with_stasis(dist_cm: f32, host_stasised: bool, wave25: bool) -> u16 {
    if wave25 && host_stasised && dist_cm >= FULL_RATE_DIST_CM {
        return 120;
    }
    if dist_cm < 5_000.0 {
        2
    } else if dist_cm < FULL_RATE_DIST_CM {
        4
    } else if dist_cm < MID_DIST_CM {
        8
    } else if wave25 && dist_cm >= FAR_DIST_CM {
        60
    } else {
        24
    }
}

/// Wave 21: wild dino `APrimalBuff` stride (kept for existing unit tests).
#[cfg(test)]
#[inline]
pub fn compute_wild_buff_stride(dist_cm: f32) -> u16 {
    compute_wild_buff_stride_with_stasis(dist_cm, false, false)
}

/// Wave 21/25: non-character ambient wild actor stride (`SupplyCrate`, `DroppedItem_Mutagen_C`,
/// `MissionSpline_*`, environmental BPs, far boss arenas).
/// <50 m: full 120 Hz, 50-150 m: stock 30 Hz, 150-200 m: 15 Hz, 200-240 m: 5 Hz, >=240 m: 2 Hz (Wave 25).
#[inline]
pub fn compute_ambient_actor_stride_w25(dist_cm: f32, wave25: bool) -> u16 {
    if dist_cm < 5_000.0 {
        1
    } else if dist_cm < FULL_RATE_DIST_CM {
        4
    } else if dist_cm < MID_DIST_CM {
        8
    } else if wave25 && dist_cm >= FAR_DIST_CM {
        60
    } else {
        24
    }
}

/// Wave 21: non-character ambient wild actor stride (kept for existing unit tests).
#[cfg(test)]
#[inline]
pub fn compute_ambient_actor_stride(dist_cm: f32) -> u16 {
    compute_ambient_actor_stride_w25(dist_cm, false)
}

#[inline]
fn vec3_sq(v: [f32; 3]) -> f32 {
    v[0] * v[0] + v[1] * v[1] + v[2] * v[2]
}

#[inline]
pub fn is_char_move_provably_stationary(
    vel: [f32; 3],
    accel: [f32; 3],
    pending_force: [f32; 3],
    pending_impulse: [f32; 3],
    pending_launch: [f32; 3],
    mode: u8,
    net_dirty: bool,
) -> bool {
    // EMovementMode (verified from ShooterGameServer.pdb & IsFalling 0x2576710):
    // 0=None, 1=Walking, 2=Falling, 3=Swimming, 4=Flying, 5=Custom.
    // Only MOVE_Falling (2) accelerates under gravity when vel==0 & accel==0.
    // Swimming/hovering dinos often have ~0.1-0.5 cm/s buoyancy jitter -> <5 cm/s (sq < 25.0) is idle.
    !net_dirty
        && mode != 2
        && vec3_sq(vel) < 25.0
        && vec3_sq(accel) < 0.25
        && vec3_sq(pending_force) == 0.0
        && vec3_sq(pending_impulse) == 0.0
        && vec3_sq(pending_launch) == 0.0
}

const STRIDE_MASK: u8 = 0x7f;
const FLAG_RECHECK_LIVE: u8 = 0x80;

/// Compact 16-byte slot (4 slots/cacheline; 2048 slots = 32 KiB L1d-resident).
#[derive(Clone, Copy, Default)]
struct AccumSlot {
    tf: usize,
    accum_dt: f32,
    skipped: u8,
    /// Low 7 bits: cached_stride (0..=127); bit 7: `recheck_live` (refuses blind fast-skip).
    stride_flags: u8,
    last_frame_lo: u16,
}

impl AccumSlot {
    #[inline(always)]
    fn cached_stride(self) -> u16 {
        (self.stride_flags & STRIDE_MASK) as u16
    }

    #[inline(always)]
    fn recheck_live(self) -> bool {
        (self.stride_flags & FLAG_RECHECK_LIVE) != 0
    }

    #[inline(always)]
    fn set_stride_flags(&mut self, stride: u16, recheck_live: bool) {
        let s = (stride.min(STRIDE_MASK as u16)) as u8;
        self.stride_flags = s | if recheck_live { FLAG_RECHECK_LIVE } else { 0 };
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TickAction {
    Skip,
    Run(f32),
}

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
        let cap = 2048;
        Self {
            slots: vec![AccumSlot::default(); cap],
            mask: cap - 1,
            len: 0,
            last_sweep_frame: 0,
            total_skipped: 0,
            total_ran: 0,
        }
    }

    #[inline(always)]
    fn find_slot(&self, tf: usize) -> Option<usize> {
        let mut idx = fast_hash(tf) & self.mask;
        let slots = self.slots.as_ptr();
        let mask = self.mask;
        loop {
            let cur = unsafe { (*slots.add(idx)).tf };
            if cur == tf {
                return Some(idx);
            }
            if cur == 0 {
                return None;
            }
            idx = (idx + 1) & mask;
        }
    }

    #[inline]
    fn get_or_insert_slot(&mut self, tf: usize, initial_stride_stagger: u16) -> usize {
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
                // Stagger initial phase once on insert so slots spread evenly across frames while
                // every steady-state cycle runs at the true full `stride` (no `stride / 2` halving).
                let init_skip = if initial_stride_stagger > 1 {
                    (((tf >> 4) as u16) % initial_stride_stagger).min(STRIDE_MASK as u16) as u8
                } else {
                    0
                };
                self.slots[idx] = AccumSlot {
                    tf,
                    accum_dt: 0.0,
                    skipped: init_skip,
                    stride_flags: 1,
                    last_frame_lo: 0,
                };
                self.len += 1;
                return idx;
            }
            idx = (idx + 1) & self.mask;
        }
    }

    #[cold]
    fn rehash(&mut self, new_cap: usize) {
        let cap = new_cap.next_power_of_two().max(2048);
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
        let frame_lo = frame as u16;
        let cap = self.slots.len();
        let old = std::mem::replace(&mut self.slots, vec![AccumSlot::default(); cap]);
        self.len = 0;
        let mask = self.mask;
        for s in old {
            if s.tf != 0 && frame_lo.wrapping_sub(s.last_frame_lo) < 4096 {
                let mut idx = fast_hash(s.tf) & mask;
                while self.slots[idx].tf != 0 {
                    idx = (idx + 1) & mask;
                }
                self.slots[idx] = s;
                self.len += 1;
            }
        }
    }

    /// Probes the table once: returns `None` when fast-skipped, or `Some(slot_hint)` (`-1` if absent,
    /// `>= 0` if present at that index) so the subsequent `step_with_hint` needs zero hash probes.
    #[inline(always)]
    pub fn try_fast_skip_or_hint(&mut self, tf: usize, delta: f32, frame: u64) -> Option<i32> {
        let Some(idx) = self.find_slot(tf) else {
            return Some(-1);
        };
        let s = &mut self.slots[idx];
        let cs = s.cached_stride();
        if cs > 1 && !s.recheck_live() {
            let next_skipped = s.skipped.saturating_add(1);
            let next_dt = s.accum_dt + delta;
            if (next_skipped as u16) < cs && next_dt < accum_cap_for_stride(cs) {
                s.skipped = next_skipped;
                s.accum_dt = next_dt;
                s.last_frame_lo = frame as u16;
                self.total_skipped += 1;
                return None;
            }
        }
        Some(idx as i32)
    }

    #[inline]
    pub fn try_fast_skip(&mut self, tf: usize, delta: f32, frame: u64) -> bool {
        self.try_fast_skip_or_hint(tf, delta, frame).is_none()
    }

    #[cfg(test)]
    #[inline]
    pub fn step(&mut self, tf: usize, delta: f32, stride: u16, frame: u64) -> TickAction {
        self.step_with_hint(tf, delta, stride, frame, false, None)
    }

    #[cfg(test)]
    #[inline]
    pub fn step_with_recheck(&mut self, tf: usize, delta: f32, stride: u16, frame: u64, recheck_live: bool) -> TickAction {
        self.step_with_hint(tf, delta, stride, frame, recheck_live, None)
    }

    /// Single-probe step: when `slot_hint` is `Some(-1)` (known absent) or `Some(idx)` (known slot),
    /// avoids re-hashing `tf`. Falls back to `find_slot`/`get_or_insert_slot` if a sweep/rehash moved it.
    #[inline]
    pub fn step_with_hint(
        &mut self,
        tf: usize,
        delta: f32,
        stride: u16,
        frame: u64,
        recheck_live: bool,
        slot_hint: Option<i32>,
    ) -> TickAction {
        let exact_full_stride = active_gt_fast(BIT_WAVE20_OPT);
        self.step_with_hint_mode(tf, delta, stride, frame, recheck_live, slot_hint, exact_full_stride)
    }

    #[inline]
    pub fn step_with_hint_mode(
        &mut self,
        tf: usize,
        delta: f32,
        stride: u16,
        frame: u64,
        recheck_live: bool,
        mut slot_hint: Option<i32>,
        exact_full_stride: bool,
    ) -> TickAction {
        if frame.wrapping_sub(self.last_sweep_frame) >= 4096 {
            self.sweep(frame);
            slot_hint = None;
        }
        let frame_lo = frame as u16;
        if stride <= 1 {
            self.total_ran += 1;
            let found = match slot_hint {
                Some(h) if h < 0 => None,
                Some(h) if (h as usize) < self.slots.len() && self.slots[h as usize].tf == tf => Some(h as usize),
                _ => self.find_slot(tf),
            };
            if let Some(idx) = found {
                let s = &mut self.slots[idx];
                let total = (s.accum_dt + delta).min(MAX_SINGLE_DT);
                s.accum_dt = 0.0;
                s.skipped = 0;
                s.set_stride_flags(1, false);
                s.last_frame_lo = frame_lo;
                return TickAction::Run(total);
            }
            return TickAction::Run(delta);
        }
        let idx = match slot_hint {
            Some(h) if h >= 0 && (h as usize) < self.slots.len() && self.slots[h as usize].tf == tf => h as usize,
            _ => self.get_or_insert_slot(tf, if exact_full_stride { stride } else { 0 }),
        };
        let s = &mut self.slots[idx];
        s.last_frame_lo = frame_lo;
        let next_dt = s.accum_dt + delta;
        let next_skipped = s.skipped.saturating_add(1);
        let due = if exact_full_stride {
            (next_skipped as u16) >= stride || next_dt >= MAX_ACCUM_DT
        } else {
            let phase_hit = ((frame.wrapping_add((tf >> 4) as u64)) % (stride as u64)) == 0;
            (next_skipped as u16) >= stride
                || next_dt >= MAX_ACCUM_DT
                || (s.skipped > 0 && phase_hit && (next_skipped as u16) >= (stride / 2).max(1))
        };
        s.set_stride_flags(stride, recheck_live);
        if due {
            s.accum_dt = 0.0;
            s.skipped = 0;
            self.total_ran += 1;
            TickAction::Run(next_dt.min(MAX_SINGLE_DT))
        } else {
            s.accum_dt = next_dt;
            s.skipped = next_skipped;
            self.total_skipped += 1;
            TickAction::Skip
        }
    }
}

/// Wave 21 inline L1-contiguous 16-byte per-batch tick metadata (4 slots/cacheline,
/// zero hashing and zero random `AccumTable` probes on fast-skipped ticks).
#[derive(Clone, Copy, Default)]
pub struct FastMeta {
    pub tf: usize,
    pub accum_dt: f32,
    pub skipped: u8,
    /// Low 7 bits: cached_stride (0 = uninitialized, 1..=127); bit 7: `recheck_live`.
    pub stride_flags: u8,
    pub _pad: u16,
}

impl FastMeta {
    #[inline(always)]
    pub fn try_fast_skip(&mut self, tf: usize, delta: f32) -> bool {
        if self.tf == tf {
            let sf = self.stride_flags;
            let cs = (sf & STRIDE_MASK) as u16;
            if cs > 1 && (sf & FLAG_RECHECK_LIVE) == 0 {
                let ns = self.skipped.saturating_add(1);
                let nd = self.accum_dt + delta;
                if (ns as u16) < cs && nd < accum_cap_for_stride(cs) {
                    self.skipped = ns;
                    self.accum_dt = nd;
                    return true;
                }
            }
        } else {
            *self = Self { tf, accum_dt: 0.0, skipped: 0, stride_flags: 0, _pad: 0 };
        }
        false
    }

    #[inline(always)]
    pub fn step(&mut self, tf: usize, delta: f32, stride: u16, recheck_live: bool) -> TickAction {
        if self.tf != tf {
            *self = Self { tf, accum_dt: 0.0, skipped: 0, stride_flags: 0, _pad: 0 };
        }
        if stride <= 1 {
            let total = (self.accum_dt + delta).min(MAX_SINGLE_DT);
            self.accum_dt = 0.0;
            self.skipped = 0;
            self.stride_flags = 1;
            return TickAction::Run(total);
        }
        let first_init = self.stride_flags == 0;
        let base_skip = if first_init {
            (((tf >> 4) as u16) % stride).min(STRIDE_MASK as u16) as u8
        } else {
            self.skipped
        };
        let next_dt = self.accum_dt + delta;
        let next_skipped = base_skip.saturating_add(1);
        let s_byte = (stride.min(STRIDE_MASK as u16)) as u8;
        self.stride_flags = s_byte | if recheck_live { FLAG_RECHECK_LIVE } else { 0 };
        if (next_skipped as u16) >= stride || next_dt >= accum_cap_for_stride(stride) {
            self.accum_dt = 0.0;
            self.skipped = 0;
            TickAction::Run(next_dt.min(MAX_SINGLE_DT))
        } else {
            self.accum_dt = next_dt;
            self.skipped = next_skipped;
            TickAction::Skip
        }
    }
}

pub struct AdaptiveState {
    cached_frame: u64,
    viewers: Vec<FVector>,
    class_flags: FastPtrMap<u16>,
    /// Maps `ACharacter*` -> its `UCharacterMovementComponent*` (observed in `eval_comp_tick`)
    /// so `eval_actor_tick` can verify live stationary state in O(1) with zero extra offsets.
    actor_char_move: FastPtrMap<usize>,
    /// One-shot hint passed from `exec_batch_prefiltered` so `eval_*_tick` skips both the
    /// duplicate `try_fast_skip` probe and the `step` hash probe.
    prefilter_tf: usize,
    prefilter_slot: i32,
    /// Wave 21 one-shot pointer to inline L1-contiguous `FastMeta` (avoids `AccumTable` hashing).
    inline_meta: *mut FastMeta,
    pub accum: AccumTable,
}

impl AdaptiveState {
    pub fn new() -> Self {
        Self {
            cached_frame: u64::MAX,
            viewers: Vec::with_capacity(64),
            class_flags: FastPtrMap::new(1024),
            actor_char_move: FastPtrMap::new(2048),
            prefilter_tf: 0,
            prefilter_slot: -1,
            inline_meta: std::ptr::null_mut(),
            accum: AccumTable::new(),
        }
    }

    #[inline(always)]
    pub fn set_inline_meta(&mut self, meta: *mut FastMeta) {
        self.inline_meta = meta;
    }

    #[inline(always)]
    fn take_inline_meta(&mut self, tf: usize) -> Option<*mut FastMeta> {
        let p = self.inline_meta;
        if !p.is_null() && unsafe { (*p).tf } == tf {
            self.inline_meta = std::ptr::null_mut();
            Some(p)
        } else {
            None
        }
    }

    #[inline(always)]
    fn step_slot(
        &mut self,
        inline: Option<*mut FastMeta>,
        tf: usize,
        delta: f32,
        stride: u16,
        frame: u64,
        recheck_live: bool,
        hint: Option<i32>,
    ) -> TickAction {
        if let Some(m) = inline {
            unsafe { (*m).step(tf, delta, stride, recheck_live) }
        } else {
            self.accum.step_with_hint(tf, delta, stride, frame, recheck_live, hint)
        }
    }

    #[inline(always)]
    pub fn set_prefilter_hint(&mut self, tf: usize, slot: i32) {
        self.prefilter_tf = tf;
        self.prefilter_slot = slot;
    }

    #[inline(always)]
    fn take_prefilter_hint(&mut self, tf: usize) -> Option<i32> {
        if self.prefilter_tf == tf {
            self.prefilter_tf = 0;
            Some(self.prefilter_slot)
        } else {
            None
        }
    }

    #[inline]
    fn refresh_viewers(&mut self, frame: u64) {
        if self.cached_frame != frame {
            self.cached_frame = frame;
            crate::stasis::fill_active_viewer_positions(&mut self.viewers);
        }
    }

    #[inline]
    fn nearest_viewer_dist_cm(&self, at: FVector, use_3d: bool) -> f32 {
        if self.viewers.is_empty() {
            return f32::INFINITY;
        }
        let mut best_sq = f32::INFINITY;
        if use_3d {
            for v in &self.viewers {
                let dx = at.x - v.x;
                let dy = at.y - v.y;
                let dz = at.z - v.z;
                let d2 = dx * dx + dy * dy + dz * dz;
                if d2 < best_sq {
                    best_sq = d2;
                }
            }
        } else {
            for v in &self.viewers {
                let dx = at.x - v.x;
                let dy = at.y - v.y;
                let d2 = dx * dx + dy * dy;
                if d2 < best_sq {
                    best_sq = d2;
                }
            }
        }
        best_sq.sqrt()
    }

    #[inline]
    fn get_class_flags(&mut self, obj: usize) -> u16 {
        if obj < 0x10000 {
            return CLASS_FULL_RATE;
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        if cls < 0x10000 {
            return CLASS_FULL_RATE;
        }
        if let Some(f) = self.class_flags.get(cls) {
            return f;
        }
        self.compute_class_flags(cls)
    }

    #[cold]
    fn compute_class_flags(&mut self, cls: usize) -> u16 {
        let mut cur = cls;
        let mut flags = 0u16;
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
                // MatineeActorManager is handled by exact-time `cpu_matinee::matinee_manager_tick`.
                || fname_eq_ascii(name_idx, b"MatineeActorManager")
            {
                flags |= CLASS_FULL_RATE;
            }
            if fname_eq_ascii(name_idx, b"PrimalBuff") {
                flags |= CLASS_BUFF;
            }
            if fname_eq_ascii(name_idx, b"AIController") {
                flags |= CLASS_AI_CTRL;
            }
            if fname_eq_ascii(name_idx, b"LevelScriptActor") {
                flags |= CLASS_LEVEL_BP;
            }
            if fname_eq_ascii(name_idx, b"MatineeActor") {
                flags |= CLASS_MATINEE;
            }
            if fname_eq_ascii(name_idx, b"Actor") {
                flags |= CLASS_ACTOR;
            }
            if fname_eq_ascii(name_idx, b"Character") {
                flags |= CLASS_CHARACTER;
            }
            if fname_eq_ascii(name_idx, b"MovementComponent") {
                flags |= CLASS_MOVE_COMP;
            }
            if fname_eq_ascii(name_idx, b"CharacterMovementComponent") {
                flags |= CLASS_CHAR_MOVE | CLASS_MOVE_COMP;
            }
            if fname_eq_ascii(name_idx, b"SkeletalMeshComponent") {
                flags |= CLASS_SKEL_MESH;
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        }
        self.class_flags.insert(cls, flags);
        flags
    }

    /// Resolves a buff's host actor (`Owner` +0x90, fallback `Instigator` +0x218) and whether that
    /// host is currently in stasis (`bInStasis` bit 0x40 at +0x88).
    #[inline]
    unsafe fn buff_host_and_stasis(buff: usize) -> (usize, bool) {
        let owner = unsafe { *((buff + ACTOR_OWNER) as *const usize) };
        let host = if is_canonical_ptr(owner) {
            owner
        } else {
            let inst = unsafe { *((buff + ACTOR_INSTIGATOR) as *const usize) };
            if is_canonical_ptr(inst) { inst } else { 0 }
        };
        let stasised = host != 0 && (unsafe { *((host + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0;
        (host, stasised)
    }

    /// Resolves `(location, is_player_team)` for an `AAIController` via its possessed `Pawn` (+0x490).
    #[inline]
    unsafe fn ai_ctrl_loc_and_team(&self, ai_ctrl: usize) -> Option<(FVector, bool)> {
        let pawn = unsafe { *((ai_ctrl + CONTROLLER_PAWN) as *const usize) };
        let target = if is_canonical_ptr(pawn) { pawn } else { ai_ctrl };
        let at = actor_root_location(target)?;
        let team = unsafe { *((target + ACTOR_TEAM) as *const i32) };
        Some((at, team >= WILD_TEAM_MAX))
    }

    #[inline]
    unsafe fn char_move_is_stationary(&self, comp: usize, actor: usize, net_dirty: bool) -> bool {
        if net_dirty || comp < 0x10000 {
            return false;
        }
        // Verify comp still belongs to `actor` and is not pending-kill before reading movement fields.
        if (unsafe { *((comp + 9) as *const u8) } & 0x41) != 0 {
            return false;
        }
        let has_cached = (unsafe { *((comp + COMP_HAS_CACHED_OWNER) as *const u8) } & 1) != 0;
        let owner = if has_cached {
            unsafe { *((comp + COMP_CACHED_OWNER) as *const usize) }
        } else {
            unsafe { *((comp + OBJ_OUTER) as *const usize) }
        };
        if owner != actor {
            return false;
        }
        let mode = unsafe { *((comp + MOVE_MODE) as *const u8) };
        let vel = unsafe { *((comp + MOVE_VELOCITY) as *const [f32; 3]) };
        let force = unsafe { *((comp + MOVE_PENDING_FORCE) as *const [f32; 3]) };
        let impulse = unsafe { *((comp + MOVE_PENDING_IMPULSE) as *const [f32; 3]) };
        let accel = unsafe { *((comp + MOVE_ACCEL) as *const [f32; 3]) };
        let launch = unsafe { *((comp + MOVE_PENDING_LAUNCH) as *const [f32; 3]) };
        is_char_move_provably_stationary(vel, accel, force, impulse, launch, mode, net_dirty)
    }

    #[inline]
    pub unsafe fn eval_actor_tick(&mut self, tf: usize, actor: usize, delta: f32) -> TickAction {
        let frame = gframe_counter();
        let inline = self.take_inline_meta(tf);
        let hint = if inline.is_some() { None } else { self.take_prefilter_hint(tf) };
        if inline.is_none() && hint.is_none() && self.accum.try_fast_skip(tf, delta, frame) {
            return TickAction::Skip;
        }
        let aflags = self.get_class_flags(actor);
        if (aflags & CLASS_FULL_RATE) != 0 {
            return self.step_slot(inline, tf, delta, 1, frame, false, hint);
        }
        let wave18 = active_gt_fast(BIT_WAVE18_OPT);
        let wave21 = active_gt_fast(BIT_WAVE21_OPT);
        let wave25 = active_gt_fast(BIT_WAVE25_OPT);
        if (aflags & CLASS_BUFF) != 0 && !wave18 {
            return self.step_slot(inline, tf, delta, 1, frame, false, hint);
        }
        if (aflags & CLASS_LEVEL_BP) != 0 {
            let stride = if active_gt_fast(BIT_ADAPTIVE_LEVEL_BP) { LEVEL_BP_STRIDE } else { 1 };
            return self.step_slot(inline, tf, delta, stride, frame, false, hint);
        }
        if (aflags & CLASS_AI_CTRL) != 0 && wave18 {
            let Some((at, is_player_team)) = (unsafe { self.ai_ctrl_loc_and_team(actor) }) else {
                return self.step_slot(inline, tf, delta, 4, frame, false, hint);
            };
            self.refresh_viewers(frame);
            let dist_cm = self.nearest_viewer_dist_cm(at, wave21);
            let stride = if !is_player_team {
                compute_wild_ai_stride(dist_cm)
            } else if dist_cm < FULL_RATE_DIST_CM {
                1
            } else {
                compute_wild_ai_stride(dist_cm)
            };
            return self.step_slot(inline, tf, delta, stride, frame, false, hint);
        }
        if (aflags & CLASS_MATINEE) != 0 {
            // Managed Matinees (`MatineeActorManager != null`) only push themselves onto the
            // manager's tick list (5 ns); `cpu_matinee` accumulates & steps the manager cleanly.
            // Unmanaged Matinees (e.g. distant `MatineeActor1_Blueprint_C`s) take `delta` directly.
            if !active_gt_fast(BIT_ADAPTIVE_MATINEE) || unsafe { *((actor + MATINEE_ACTOR_MANAGER_PTR) as *const usize) } != 0 {
                return self.step_slot(inline, tf, delta, 1, frame, false, hint);
            }
            if wave18 {
                let dist_cm = if let Some(at) = actor_root_location(actor) {
                    self.refresh_viewers(frame);
                    self.nearest_viewer_dist_cm(at, wave21)
                } else {
                    f32::INFINITY
                };
                let stride = compute_unmanaged_matinee_stride(dist_cm);
                return self.step_slot(inline, tf, delta, stride, frame, false, hint);
            }
        }
        let (buff_host, buff_host_stasised) = if (aflags & CLASS_BUFF) != 0 && wave25 {
            unsafe { Self::buff_host_and_stasis(actor) }
        } else {
            (0, false)
        };
        let at_opt = actor_root_location(actor).or_else(|| {
            if buff_host != 0 {
                actor_root_location(buff_host)
            } else {
                None
            }
        });
        let Some(at) = at_opt else {
            if wave25 && (aflags & CLASS_BUFF) != 0 && buff_host_stasised {
                return self.step_slot(inline, tf, delta, 120, frame, false, hint);
            }
            return self.step_slot(inline, tf, delta, 1, frame, false, hint);
        };
        self.refresh_viewers(frame);
        let dist_cm = self.nearest_viewer_dist_cm(at, wave21);
        let net_dirty = (unsafe { *((actor + ACTOR_NET_DIRTY_BYTE) as *const u8) } & 1) != 0;
        let team = unsafe { *((actor + ACTOR_TEAM) as *const i32) };
        let is_player_team = team >= WILD_TEAM_MAX
            || (buff_host != 0 && unsafe { *((buff_host + ACTOR_TEAM) as *const i32) } >= WILD_TEAM_MAX);
        if (aflags & CLASS_BUFF) != 0 {
            if is_player_team {
                if dist_cm < MID_DIST_CM {
                    return self.step_slot(inline, tf, delta, 1, frame, false, hint);
                }
                return self.step_slot(inline, tf, delta, 24, frame, false, hint);
            }
            let stride = if wave21 {
                compute_wild_buff_stride_with_stasis(dist_cm, buff_host_stasised, wave25)
            } else if dist_cm < FULL_RATE_DIST_CM {
                1
            } else if dist_cm < MID_DIST_CM {
                8
            } else {
                24
            };
            return self.step_slot(inline, tf, delta, stride, frame, false, hint);
        }
        if !is_player_team
            && !net_dirty
            && active_gt_fast(BIT_STATIONARY_DINO_ACTOR)
        {
            let mc = self.actor_char_move.get(actor).or_else(|| {
                if (aflags & CLASS_CHARACTER) == 0 {
                    return None;
                }
                let p = unsafe { *((actor + CHAR_MOVEMENT_COMP) as *const usize) };
                if is_canonical_ptr(p) && (self.get_class_flags(p) & CLASS_CHAR_MOVE) != 0 {
                    self.actor_char_move.insert(actor, p);
                    Some(p)
                } else {
                    None
                }
            });
            if let Some(mc) = mc
                && unsafe { self.char_move_is_stationary(mc, actor, net_dirty) }
            {
                let stride = compute_stationary_actor_stride(dist_cm, is_player_team);
                let recheck_limit = if wave18 { STATIONARY_ACTOR_NEAR_CM } else { FULL_RATE_DIST_CM };
                let recheck_live = dist_cm < recheck_limit && stride > 1;
                return self.step_slot(inline, tf, delta, stride, frame, recheck_live, hint);
            }
        }
        if wave18 && !is_player_team && (aflags & CLASS_CHARACTER) != 0 {
            let stride = compute_wild_actor_stride(dist_cm);
            return self.step_slot(inline, tf, delta, stride, frame, false, hint);
        }
        if wave21 && !is_player_team && (aflags & CLASS_CHARACTER) == 0 {
            let mut stride = compute_ambient_actor_stride_w25(dist_cm, wave25);
            if net_dirty && dist_cm < FULL_RATE_DIST_CM {
                stride = stride.min(4);
            }
            return self.step_slot(inline, tf, delta, stride, frame, false, hint);
        }
        let far_non_char = wave18 && dist_cm >= FULL_RATE_DIST_CM && (aflags & CLASS_CHARACTER) == 0;
        let obs = TickObs {
            dist_cm,
            speed_sq: 0.0,
            accel_sq: 0.0,
            net_dirty: if (wave18 && !is_player_team && dist_cm >= FULL_RATE_DIST_CM) || far_non_char {
                false
            } else {
                net_dirty
            },
            is_walking_or_idle: true,
            is_player_team,
        };
        let mut stride = compute_stride(&obs);
        if wave18 && net_dirty && ((!is_player_team && dist_cm >= FULL_RATE_DIST_CM) || far_non_char) {
            stride = stride.min(4);
        }
        self.step_slot(inline, tf, delta, stride, frame, false, hint)
    }

    #[inline]
    pub unsafe fn eval_comp_tick(&mut self, tf: usize, comp: usize, delta: f32) -> TickAction {
        let frame = gframe_counter();
        let inline = self.take_inline_meta(tf);
        let hint = if inline.is_some() { None } else { self.take_prefilter_hint(tf) };
        if inline.is_none() && hint.is_none() && self.accum.try_fast_skip(tf, delta, frame) {
            return TickAction::Skip;
        }
        let has_cached = (unsafe { *((comp + COMP_HAS_CACHED_OWNER) as *const u8) } & 1) != 0;
        let cached = unsafe { *((comp + COMP_CACHED_OWNER) as *const usize) };
        let outer = unsafe { *((comp + OBJ_OUTER) as *const usize) };
        let outer_is_actor = !has_cached && outer >= 0x10000 && (self.get_class_flags(outer) & CLASS_ACTOR) != 0;
        let Some(actor) = component_owner(has_cached, cached, outer, outer_is_actor) else {
            return self.step_slot(inline, tf, delta, 1, frame, false, hint);
        };
        let owner_flags = self.get_class_flags(actor);
        if (owner_flags & CLASS_FULL_RATE) != 0 {
            return self.step_slot(inline, tf, delta, 1, frame, false, hint);
        }
        let wave18 = active_gt_fast(BIT_WAVE18_OPT);
        let wave21 = active_gt_fast(BIT_WAVE21_OPT);
        let wave25 = active_gt_fast(BIT_WAVE25_OPT);
        if (owner_flags & CLASS_BUFF) != 0 && !wave18 {
            return self.step_slot(inline, tf, delta, 1, frame, false, hint);
        }
        if (owner_flags & CLASS_AI_CTRL) != 0 && wave18 {
            let Some((at, is_player_team)) = (unsafe { self.ai_ctrl_loc_and_team(actor) }) else {
                return self.step_slot(inline, tf, delta, 4, frame, false, hint);
            };
            self.refresh_viewers(frame);
            let dist_cm = self.nearest_viewer_dist_cm(at, wave21);
            let stride = if !is_player_team {
                compute_wild_ai_stride(dist_cm)
            } else if dist_cm < FULL_RATE_DIST_CM {
                1
            } else {
                compute_wild_ai_stride(dist_cm)
            };
            return self.step_slot(inline, tf, delta, stride, frame, false, hint);
        }
        let (buff_host, buff_host_stasised) = if (owner_flags & CLASS_BUFF) != 0 && wave25 {
            unsafe { Self::buff_host_and_stasis(actor) }
        } else {
            (0, false)
        };
        let at_opt = actor_root_location(actor).or_else(|| {
            if buff_host != 0 {
                actor_root_location(buff_host)
            } else {
                None
            }
        });
        let Some(at) = at_opt else {
            if wave25 && (owner_flags & CLASS_BUFF) != 0 && buff_host_stasised {
                return self.step_slot(inline, tf, delta, 120, frame, false, hint);
            }
            return self.step_slot(inline, tf, delta, 1, frame, false, hint);
        };
        self.refresh_viewers(frame);
        let dist_cm = self.nearest_viewer_dist_cm(at, wave21);
        let net_dirty = (unsafe { *((actor + ACTOR_NET_DIRTY_BYTE) as *const u8) } & 1) != 0;
        let team = unsafe { *((actor + ACTOR_TEAM) as *const i32) };
        let is_player_team = team >= WILD_TEAM_MAX
            || (buff_host != 0 && unsafe { *((buff_host + ACTOR_TEAM) as *const i32) } >= WILD_TEAM_MAX);
        let cflags = self.get_class_flags(comp);
        if wave25 && (owner_flags & CLASS_BUFF) != 0 && !is_player_team && (cflags & CLASS_SKEL_MESH) != 0 {
            let stride = compute_wild_buff_stride_with_stasis(dist_cm, buff_host_stasised, true);
            return self.step_slot(inline, tf, delta, stride, frame, false, hint);
        }
        if (cflags & CLASS_CHAR_MOVE) != 0 {
            if self.actor_char_move.get(actor) != Some(comp) {
                self.actor_char_move.insert(actor, comp);
            }
            let vel = unsafe { *((comp + MOVE_VELOCITY) as *const [f32; 3]) };
            let force = unsafe { *((comp + MOVE_PENDING_FORCE) as *const [f32; 3]) };
            let impulse = unsafe { *((comp + MOVE_PENDING_IMPULSE) as *const [f32; 3]) };
            let accel = unsafe { *((comp + MOVE_ACCEL) as *const [f32; 3]) };
            let launch = unsafe { *((comp + MOVE_PENDING_LAUNCH) as *const [f32; 3]) };
            let mode = unsafe { *((comp + MOVE_MODE) as *const u8) };
            let sp2 = vec3_sq(vel);
            let ac2 = vec3_sq(accel);
            let wave20 = active_gt_fast(BIT_WAVE20_OPT);
            if active_gt_fast(BIT_STATIONARY_MOVE)
                && is_char_move_provably_stationary(vel, accel, force, impulse, launch, mode, net_dirty)
            {
                let stride = compute_stationary_move_stride(dist_cm, is_player_team);
                let recheck_limit = if wave18 && !is_player_team { 5_000.0 } else { FULL_RATE_DIST_CM };
                let recheck_live = dist_cm < recheck_limit && stride > 1;
                return match self.step_slot(inline, tf, delta, stride, frame, recheck_live, hint) {
                    TickAction::Run(d) if wave20 && !is_player_team && stride > 1 => {
                        TickAction::Run(d.min(STATIONARY_MOVE_MAX_DT))
                    }
                    other => other,
                };
            }
            if wave18 && !is_player_team {
                let buried_idle_far = sp2 < 25.0
                    && ac2 < 0.25
                    && vec3_sq(force) == 0.0
                    && vec3_sq(impulse) == 0.0
                    && vec3_sq(launch) == 0.0;
                let active_motion = sp2 > 25.0 || ac2 > 1.0 || mode == 2;
                let stride = compute_wild_move_stride(dist_cm, active_motion, buried_idle_far);
                return match self.step_slot(inline, tf, delta, stride, frame, false, hint) {
                    TickAction::Run(d)
                        if (wave21 && dist_cm >= FULL_RATE_DIST_CM && stride > 1)
                            || (wave20 && buried_idle_far && dist_cm >= FULL_RATE_DIST_CM) =>
                    {
                        // Cap far (>150 m) wild CharacterMovement dt at 1 stock-30Hz step so
                        // PhysWalking/PhysFalling never runs 4-8 redundant PhysX sweep/EPA substeps.
                        TickAction::Run(d.min(STATIONARY_MOVE_MAX_DT))
                    }
                    other => other,
                };
            }
            let obs = TickObs {
                dist_cm,
                speed_sq: sp2,
                accel_sq: ac2,
                net_dirty,
                is_walking_or_idle: mode != 2,
                is_player_team,
            };
            let stride = compute_stride(&obs);
            return self.step_slot(inline, tf, delta, stride, frame, false, hint);
        }
        if wave21 && !is_player_team && (cflags & CLASS_SKEL_MESH) != 0 {
            let stride = compute_wild_skel_stride(dist_cm);
            return self.step_slot(inline, tf, delta, stride, frame, false, hint);
        }
        let speed_sq = if (cflags & CLASS_MOVE_COMP) != 0 {
            vec3_sq(unsafe { *((comp + MOVE_VELOCITY) as *const [f32; 3]) })
        } else {
            0.0
        };
        let obs = TickObs {
            dist_cm,
            speed_sq,
            accel_sq: 0.0,
            net_dirty: if wave18 && !is_player_team && dist_cm >= FULL_RATE_DIST_CM { false } else { net_dirty },
            is_walking_or_idle: true,
            is_player_team,
        };
        let mut stride = compute_stride(&obs);
        if wave18 && net_dirty && !is_player_team && dist_cm >= FULL_RATE_DIST_CM {
            stride = stride.min(4);
        }
        self.step_slot(inline, tf, delta, stride, frame, false, hint)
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
    fn combat_range_and_net_dirty_run_full_rate_and_stride_increases_with_distance() {
        // Combat range (<150 m) and net-dirty actors never skip ticks.
        assert_eq!(compute_stride(&obs(0.0, 0.0, 0.0, false, true, false)), 1);
        assert_eq!(compute_stride(&obs(149.9, 0.0, 0.0, false, true, false)), 1);
        assert_eq!(compute_stride(&obs(500.0, 0.0, 0.0, true, true, false)), 1);

        // Moving actors never tick slower than idle actors at the same distance, and
        // stride never decreases as distance increases.
        let dists = [100.0, 175.0, 220.0, 260.0, f32::INFINITY];
        for player_team in [false, true] {
            let mut prev_idle = 1;
            let mut prev_moving = 1;
            for d in dists {
                let idle = compute_stride(&obs(d, 0.0, 0.0, false, true, player_team));
                let moving = compute_stride(&obs(d, 100.0, 0.0, false, true, player_team));
                assert!(moving <= idle, "moving ({moving}) slower than idle ({idle}) at {d} m");
                assert!(idle >= prev_idle && moving >= prev_moving);
                prev_idle = idle;
                prev_moving = moving;
            }
            assert!(prev_idle > 1, "distant actors must reduce tick rate");
        }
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
    fn stale_entries_are_evicted_after_4096_frames() {
        let mut tbl = AccumTable::new();
        let dt = 1.0 / 120.0;
        assert_eq!(tbl.step(0x2000, dt, 24, 1), TickAction::Skip);
        // Trigger sweep 4999 frames later; 0x2000's stale accumulated dt must be discarded.
        let _ = tbl.step(0x3000, dt, 24, 5000);
        assert!(!tbl.try_fast_skip(0x2000, dt, 5001));
        assert_eq!(tbl.step(0x2000, dt, 1, 5001), TickAction::Run(dt));
    }

    #[test]
    fn component_owner_follows_get_owner_not_raw_outer() {
        assert_eq!(component_owner(true, 0x7000_0000, 0x6000_0000, false), Some(0x7000_0000));
        assert_eq!(component_owner(true, 0, 0x6000_0000, true), None);
        assert_eq!(component_owner(false, 0, 0x6000_0000, true), Some(0x6000_0000));
        assert_eq!(component_owner(false, 0, 0x6000_0000, false), None);
        assert_eq!(component_owner(false, 0, 0, true), None);
    }

    #[test]
    fn stationary_move_recheck_wakes_immediately_on_force_impulse_launch_or_accel() {
        let z = [0.0f32; 3];
        // Walking(1), Swimming(3) with <5 cm/s buoyancy jitter, Flying(4) hovering are stationary.
        assert!(is_char_move_provably_stationary(z, z, z, z, z, 1, false));
        assert!(is_char_move_provably_stationary([0.3, -0.2, 0.0], z, z, z, z, 3, false));
        assert!(is_char_move_provably_stationary(z, z, z, z, z, 4, false));
        // Falling(2), moving >=5 cm/s, accelerating, forces/impulses/launches, or net_dirty wake immediately.
        assert!(!is_char_move_provably_stationary(z, z, z, z, z, 2, false)); // falling
        assert!(!is_char_move_provably_stationary([6.0, 0.0, 0.0], z, z, z, z, 1, false));
        assert!(!is_char_move_provably_stationary(z, [1.0, 0.0, 0.0], z, z, z, 1, false));
        assert!(!is_char_move_provably_stationary(z, z, [0.0, 0.0, 10.0], z, z, 1, false));
        assert!(!is_char_move_provably_stationary(z, z, z, [50.0, 0.0, 0.0], z, 1, false));
        assert!(!is_char_move_provably_stationary(z, z, z, z, [0.0, 0.0, 300.0], 1, false));
        assert!(!is_char_move_provably_stationary(z, z, z, z, z, 1, true));  // net_dirty

        // Near player (<15 m wild, <30 m tame) stays full 120 Hz; beyond uses stride 8 with recheck_live.
        assert_eq!(compute_stationary_move_stride(1_499.0, false), 1);
        assert_eq!(compute_stationary_move_stride(1_500.0, false), 8);
        assert_eq!(compute_stationary_move_stride(2_999.0, true), 1);
        assert_eq!(compute_stationary_move_stride(3_000.0, true), 8);

        // recheck_live slot must NEVER be blind-skipped by try_fast_skip!
        let mut tbl = AccumTable::new();
        let dt = 1.0 / 120.0;
        assert_eq!(tbl.step_with_recheck(0x4000, dt, 8, 1, true), TickAction::Skip);
        assert!(!tbl.try_fast_skip(0x4000, dt, 2), "recheck_live slot must not blind-skip");
        // Instant wake on frame 2 flushes accumulated dt exactly (2 * dt)!
        assert_eq!(tbl.step_with_recheck(0x4000, dt, 1, 2, false), TickAction::Run(2.0 * dt));
    }

    #[test]
    fn accum_slot_is_16_bytes_and_hint_path_matches_exact_time() {
        assert_eq!(std::mem::size_of::<AccumSlot>(), 16);
        let mut tbl = AccumTable::new();
        let dt = 1.0 / 120.0;
        let mut integrated = 0.0f32;
        for f in 1..=600u64 {
            let stride = if f < 300 { 16 } else { 1 };
            if let Some(hint) = tbl.try_fast_skip_or_hint(0x5000, dt, f) {
                if let TickAction::Run(d) = tbl.step_with_hint(0x5000, dt, stride, f, false, Some(hint)) {
                    integrated += d;
                }
            }
        }
        if let TickAction::Run(d) = tbl.step_with_hint(0x5000, dt, 1, 601, false, None) {
            integrated += d;
        }
        assert!((integrated - 601.0 * dt).abs() < 1e-3);
    }

    #[test]
    fn wave18_wild_ai_actor_move_and_matinee_strides_preserve_combat_and_cut_distant_work() {
        // Wild AI: <30 m -> 60 Hz (2x stock), 30-150 m -> stock 30 Hz, >200 m -> 5 Hz.
        assert_eq!(compute_wild_ai_stride(2_999.0), 2);
        assert_eq!(compute_wild_ai_stride(3_000.0), 4);
        assert_eq!(compute_wild_ai_stride(14_999.0), 4);
        assert_eq!(compute_wild_ai_stride(17_500.0), 12);
        assert_eq!(compute_wild_ai_stride(25_000.0), 24);

        // Wild Actor::Tick: <30 m -> 120 Hz, 30-60 m -> 60 Hz, 60-150 m -> stock 30 Hz.
        assert_eq!(compute_wild_actor_stride(2_500.0), 1);
        assert_eq!(compute_wild_actor_stride(4_500.0), 2);
        assert_eq!(compute_wild_actor_stride(10_000.0), 4);
        assert_eq!(compute_wild_actor_stride(25_000.0), 24);

        // Wild CharacterMovement: <50 m full 120 Hz; 50-150 m 60 Hz; distant buried Purlovia 5 Hz!
        assert_eq!(compute_wild_move_stride(4_999.0, true, false), 1);
        assert_eq!(compute_wild_move_stride(5_000.0, true, false), 2);
        assert_eq!(compute_wild_move_stride(16_000.0, true, false), 6);
        assert_eq!(compute_wild_move_stride(16_000.0, true, true), 24);
        assert_eq!(compute_wild_move_stride(25_000.0, true, false), 12);
        assert_eq!(compute_wild_move_stride(25_000.0, false, false), 24);

        // Ambient unmanaged MatineeActor: 15 Hz near, 5 Hz far.
        assert_eq!(compute_unmanaged_matinee_stride(5_000.0), 8);
        assert_eq!(compute_unmanaged_matinee_stride(16_000.0), 24);
    }

    #[test]
    fn wave20_exact_full_stride_staggers_on_insert_and_conserves_exact_dt_without_halving() {
        let mut tbl = AccumTable::new();
        let dt = 1.0 / 120.0;
        let mut integrated = 0.0f32;
        let mut runs = 0u32;
        for f in 1..=1200u64 {
            if let Some(h) = tbl.try_fast_skip_or_hint(0x7050, dt, f) {
                if let TickAction::Run(d) = tbl.step_with_hint_mode(0x7050, dt, 24, f, false, Some(h), true) {
                    integrated += d;
                    runs += 1;
                }
            }
        }
        if let TickAction::Run(d) = tbl.step_with_hint_mode(0x7050, dt, 1, 1201, false, None, true) {
            integrated += d;
        }
        // True stride 24 over 1200 frames = ~50 runs (not ~90-100 from stride/2 halving!) and exact dt.
        assert!((49..=52).contains(&runs), "expected ~50 runs at true stride 24, got {runs}");
        assert!((integrated - 1201.0 * dt).abs() < 1e-3, "integrated={integrated}");
    }

    #[test]
    fn wave21_cached_slot_fast_skip_and_wild_skel_buff_ambient_strides() {
        assert_eq!(compute_wild_skel_stride(2_999.0), 2);
        assert_eq!(compute_wild_skel_stride(3_000.0), 4);
        assert_eq!(compute_wild_skel_stride(14_999.0), 4);
        assert_eq!(compute_wild_skel_stride(17_500.0), 12);
        assert_eq!(compute_wild_skel_stride(25_000.0), 24);

        assert_eq!(compute_wild_buff_stride(4_999.0), 2);
        assert_eq!(compute_wild_buff_stride(5_000.0), 4);
        assert_eq!(compute_wild_buff_stride(17_500.0), 8);
        assert_eq!(compute_wild_buff_stride(25_000.0), 24);

        assert_eq!(compute_ambient_actor_stride(4_999.0), 1);
        assert_eq!(compute_ambient_actor_stride(5_000.0), 4);
        assert_eq!(compute_ambient_actor_stride(17_500.0), 8);
        assert_eq!(compute_ambient_actor_stride(25_000.0), 24);

        // L1-contiguous 16-byte inline FastMeta conserves exact dt with zero hash-table access.
        assert_eq!(std::mem::size_of::<FastMeta>(), 16);
        let dt = 1.0 / 120.0;
        let mut fm = FastMeta::default();
        let mut fm_int = 0.0f32;
        let mut fm_runs = 0u32;
        for f in 1..=600u64 {
            let stride = if f < 300 { 16 } else { 4 };
            if fm.try_fast_skip(0x9900, dt) {
                continue;
            }
            if let TickAction::Run(d) = fm.step(0x9900, dt, stride, false) {
                fm_int += d;
                fm_runs += 1;
            }
        }
        if let TickAction::Run(d) = fm.step(0x9900, dt, 1, false) {
            fm_int += d;
        }
        assert!((fm_int - 601.0 * dt).abs() < 1e-3, "fm_int={fm_int}");
        assert!((90..=100).contains(&fm_runs), "expected ~94 runs, got {fm_runs}");
    }

    #[test]
    fn wave25_stasised_buff_and_far_ambient_strides() {
        // Stasised wild buff >=150 m paces to 1 Hz (stride 120) with 1.0 s accum cap.
        assert_eq!(compute_wild_buff_stride_with_stasis(25_000.0, true, true), 120);
        assert_eq!(compute_wild_buff_stride_with_stasis(16_000.0, true, true), 120);
        // Within 150 m (even if flag lags) stays at full combat/mid rate.
        assert_eq!(compute_wild_buff_stride_with_stasis(4_000.0, true, true), 2);
        assert_eq!(compute_wild_buff_stride_with_stasis(10_000.0, true, true), 4);
        // Far (>=240 m) non-stasised wild buff & ambient actor pace to 2 Hz (stride 60).
        assert_eq!(compute_wild_buff_stride_with_stasis(25_000.0, false, true), 60);
        assert_eq!(compute_ambient_actor_stride_w25(25_000.0, true), 60);
        assert_eq!(compute_ambient_actor_stride_w25(4_999.0, true), 1);
        assert_eq!(compute_ambient_actor_stride_w25(10_000.0, true), 4);
        assert_eq!(accum_cap_for_stride(24), MAX_ACCUM_DT);
        assert_eq!(accum_cap_for_stride(60), 1.0);
        assert_eq!(accum_cap_for_stride(120), 1.0);

        // Verify FastMeta actually reaches ~1 Hz at stride 120 (not clamped to 5 Hz by 0.20s).
        let dt = 1.0 / 120.0;
        let mut fm = FastMeta::default();
        let mut runs = 0u32;
        for _ in 0..1200 {
            if fm.try_fast_skip(0xaa00, dt) {
                continue;
            }
            if let TickAction::Run(_) = fm.step(0xaa00, dt, 120, false) {
                runs += 1;
            }
        }
        assert!((9..=11).contains(&runs), "expected ~10 runs (1 Hz) over 10s, got {runs}");
    }
}
