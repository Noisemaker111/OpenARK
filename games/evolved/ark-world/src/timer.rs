//! Exact Wildcard / UE 4.5 `FTimerManager` semantics with O(log N) indexed operations.
//!
//! Ground truth verified against `ShooterGameServer.pdb` (`FTimerManager::Tick` `0x2714420`,
//! `HeapPushActive` `0x2712dd0`, `HeapLinkTimer` `0x2712d40`) and `ark-server-abi/src/prefetch.rs`:
//! - `InternalTime: f64` advances by `delta as f64` at the start of `Tick`.
//! - Due check is strict `InternalTime > ExpireTime` (`comisd [node+0x10], [mgr+0xb0]; jae break`;
//!   equal `ExpireTime == InternalTime` does not fire yet, and `NaN` never fires).
//! - Equal `ExpireTime` tie order in `HeapLinkTimer`: walks forward while `node.ExpireTime < new.ExpireTime`,
//!   then inserts `new` BEFORE the first node with `ExpireTime >= new.ExpireTime` — strictly **LIFO**
//!   on equal `ExpireTime` (`(OrderedF64(expire_time), Reverse(insert_seq))`).
//! - Looping timers reschedule once per tick to `InternalTime + Rate` and wait until the due loop
//!   finishes before re-entering the active set (never re-firing inside the same tick).
//! - Timers created before this frame's tick (or inside a timer callback during `Tick`) enter
//!   `Pending` with relative delay, and promote to `Active` with `ExpireTime = delay + InternalTime`
//!   at the end of `Tick`.
//! - Every active insert, cancel, pause, and pop-min is **O(log N)** via `BTreeSet` (never linear scan).

use crate::store::ObjectId;
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeSet, HashMap};
use std::mem::size_of;

/// Generational handle to a managed timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TimerHandle {
    pub index: u32,
    pub generation: u32,
}

impl TimerHandle {
    pub const INVALID: Self = Self { index: u32::MAX, generation: 0 };
}

/// Lifecycle state matching UE 4.5 `ETimerStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerStatus {
    Pending,
    Active,
    Paused,
    Executing,
}

/// Total-ordered `f64` key for `BTreeSet` indexing (normalizes `-0.0` to `+0.0`).
#[derive(Clone, Copy, Debug)]
struct OrderedF64(f64);

impl OrderedF64 {
    #[inline]
    fn norm(v: f64) -> f64 {
        if v == 0.0 { 0.0 } else { v }
    }
}

impl PartialEq for OrderedF64 {
    fn eq(&self, other: &Self) -> bool {
        Self::norm(self.0).total_cmp(&Self::norm(other.0)) == Ordering::Equal
    }
}

impl Eq for OrderedF64 {}

impl PartialOrd for OrderedF64 {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedF64 {
    fn cmp(&self, other: &Self) -> Ordering {
        Self::norm(self.0).total_cmp(&Self::norm(other.0))
    }
}

/// Exact Wildcard tie-breaking sort key: earliest `expire_time` first; on equal `expire_time`,
/// most recently inserted (`Reverse(insert_seq)`) first (matching `FTimerManager::HeapLinkTimer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ActiveKey {
    expire_time: OrderedF64,
    rev_seq: Reverse<u64>,
    index: u32,
}

#[derive(Clone, Copy, Debug)]
struct TimerSlot {
    generation: u32,
    alive: bool,
    status: TimerStatus,
    owner: Option<ObjectId>,
    callback_id: u64,
    rate: f32,
    looping: bool,
    /// Absolute expire time when `Active`/`Executing`, relative remaining time when `Pending`/`Paused`.
    expire_or_remaining: f64,
    /// Sequence number for the current active queue entry (used for O(log N) removal).
    active_seq: u64,
    /// True while a fired looping timer sits in the mid-tick `LoopingHeap` (`FTimerManager::Tick @ 0x142714420`)
    /// awaiting reinsertion into `active` after the current due loop ends.
    pending_loop_reinsert: bool,
}

/// O(log N) UE 4.5 / Wildcard `FTimerManager`.
#[derive(Clone, Debug, Default)]
pub struct TimerManager {
    slots: Vec<TimerSlot>,
    free_list: Vec<u32>,
    alive_count: usize,
    internal_time: f64,
    last_ticked_frame: Option<u64>,
    in_tick: bool,
    next_seq: u64,
    /// Active timers sorted by `(ExpireTime asc, insert_seq desc)` in O(log N).
    active: BTreeSet<ActiveKey>,
    /// Timers queued before this frame's tick or inside a callback, promoted at end of `Tick`.
    /// Each entry carries its pending token (`active_seq`) so pause+unpause never promotes a stale entry.
    pending: Vec<(TimerHandle, u64)>,
    /// Looping timers waiting to re-enter `active` after the current tick's due loop ends.
    reinsert_looping: Vec<(TimerHandle, f64)>,
    /// Per-owner index for O(K log N) `clear_all_timers_for_object`.
    by_owner: HashMap<ObjectId, Vec<TimerHandle>>,
    currently_executing: Option<TimerHandle>,
}

impl TimerManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn internal_time(&self) -> f64 {
        self.internal_time
    }

    pub fn len(&self) -> usize {
        self.alive_count
    }

    pub fn is_empty(&self) -> bool {
        self.alive_count == 0
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    #[inline]
    fn slot(&self, h: TimerHandle) -> Option<&TimerSlot> {
        let s = self.slots.get(h.index as usize)?;
        (s.alive && s.generation == h.generation).then_some(s)
    }

    #[inline]
    fn has_been_ticked_this_frame(&self, frame_counter: u64) -> bool {
        !self.in_tick && self.last_ticked_frame == Some(frame_counter)
    }

    /// Creates a timer bound to optional `owner` with `rate` seconds, `looping`, and optional
    /// `first_delay` (if `None` or `< 0.0`, uses `rate`, matching UE 4.5 `FirstDelay`).
    pub fn set_timer(
        &mut self,
        owner: Option<ObjectId>,
        rate: f32,
        looping: bool,
        first_delay: Option<f32>,
        frame_counter: u64,
        callback_id: u64,
    ) -> TimerHandle {
        if !rate.is_finite() || rate <= 0.0 {
            return TimerHandle::INVALID;
        }
        let delay = match first_delay {
            Some(d) if d.is_finite() && d >= 0.0 => f64::from(d),
            _ => f64::from(rate),
        };
        self.insert_timer(owner, rate, looping, delay, frame_counter, callback_id, false)
    }

    /// Schedules a one-shot callback to run on the next tick (`FTimerManager::InternalSetTimerForNextTick @ 0x142713490`).
    ///
    /// Unlike `set_timer`, Wildcard inserts next-tick timers directly into `ActiveTimerHeap` with
    /// `ExpireTime = InternalTime` (never `PendingTimerList`). Because the due check is strict
    /// `InternalTime > ExpireTime`, it never fires in the same tick and always fires on the very
    /// next tick with `dt > 0`.
    pub fn set_timer_for_next_tick(
        &mut self,
        owner: Option<ObjectId>,
        frame_counter: u64,
        callback_id: u64,
    ) -> TimerHandle {
        self.insert_timer(owner, 0.0, false, 0.0, frame_counter, callback_id, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_timer(
        &mut self,
        owner: Option<ObjectId>,
        rate: f32,
        looping: bool,
        delay: f64,
        frame_counter: u64,
        callback_id: u64,
        force_active: bool,
    ) -> TimerHandle {
        let (index, generation) = if let Some(idx) = self.free_list.pop() {
            let next_gen = self.slots[idx as usize].generation.wrapping_add(1).max(1);
            (idx, next_gen)
        } else {
            let idx = u32::try_from(self.slots.len()).expect("timer count fits in u32");
            self.slots.push(TimerSlot {
                generation: 1,
                alive: false,
                status: TimerStatus::Pending,
                owner: None,
                callback_id: 0,
                rate: 0.0,
                looping: false,
                expire_or_remaining: 0.0,
                active_seq: 0,
                pending_loop_reinsert: false,
            });
            (idx, 1)
        };
        let handle = TimerHandle { index, generation };
        let go_active_now = force_active || self.has_been_ticked_this_frame(frame_counter);

        let (status, expire_or_remaining, active_seq) = if go_active_now {
            self.next_seq += 1;
            let seq = self.next_seq;
            let expire = self.internal_time + delay;
            self.active.insert(ActiveKey {
                expire_time: OrderedF64(expire),
                rev_seq: Reverse(seq),
                index,
            });
            (TimerStatus::Active, expire, seq)
        } else {
            self.next_seq += 1;
            let seq = self.next_seq;
            self.pending.push((handle, seq));
            (TimerStatus::Pending, delay, seq)
        };

        self.slots[index as usize] = TimerSlot {
            generation,
            alive: true,
            status,
            owner,
            callback_id,
            rate,
            looping,
            expire_or_remaining,
            active_seq,
            pending_loop_reinsert: false,
        };
        self.alive_count += 1;
        if let Some(obj) = owner {
            self.by_owner.entry(obj).or_default().push(handle);
        }
        handle
    }

    /// Cancels and frees a timer in O(log N). Safe to call on the currently executing timer.
    pub fn clear_timer(&mut self, handle: TimerHandle) -> bool {
        let Some(s) = self.slot(handle).copied() else { return false };
        if s.status == TimerStatus::Active && !s.pending_loop_reinsert {
            self.active.remove(&ActiveKey {
                expire_time: OrderedF64(s.expire_or_remaining),
                rev_seq: Reverse(s.active_seq),
                index: handle.index,
            });
        }
        if let Some(obj) = s.owner
            && let Some(list) = self.by_owner.get_mut(&obj)
        {
            list.retain(|&h| h != handle);
            if list.is_empty() {
                self.by_owner.remove(&obj);
            }
        }
        let slot = &mut self.slots[handle.index as usize];
        slot.alive = false;
        slot.pending_loop_reinsert = false;
        self.alive_count -= 1;
        self.free_list.push(handle.index);
        true
    }

    /// Clears every timer bound to `owner` in O(K log N). Returns how many timers were cleared.
    pub fn clear_all_timers_for_object(&mut self, owner: ObjectId) -> usize {
        let Some(handles) = self.by_owner.remove(&owner) else {
            return 0;
        };
        let mut count = 0;
        for h in handles {
            if self.clear_timer(h) {
                count += 1;
            }
        }
        count
    }

    /// Pauses an active, pending, or currently executing timer in O(log N)
    /// (`FTimerManager::InternalPauseTimer @ 0x1427142f0`).
    ///
    /// Pausing a non-looping timer while it is `Executing` clears it rather than moving it to
    /// `Paused`, matching Wildcard's `Status != Executing || bLoop` guard so a one-shot timer
    /// can never be re-fired by `unpause_timer`.
    pub fn pause_timer(&mut self, handle: TimerHandle) -> bool {
        let Some(s) = self.slot(handle).copied() else { return false };
        match s.status {
            TimerStatus::Paused => return true,
            TimerStatus::Active => {
                if !s.pending_loop_reinsert {
                    self.active.remove(&ActiveKey {
                        expire_time: OrderedF64(s.expire_or_remaining),
                        rev_seq: Reverse(s.active_seq),
                        index: handle.index,
                    });
                }
                let remaining = (s.expire_or_remaining - self.internal_time).max(0.0);
                let slot = &mut self.slots[handle.index as usize];
                slot.status = TimerStatus::Paused;
                slot.expire_or_remaining = remaining;
                slot.pending_loop_reinsert = false;
            }
            TimerStatus::Pending => {
                let slot = &mut self.slots[handle.index as usize];
                slot.status = TimerStatus::Paused;
                slot.active_seq = 0;
            }
            TimerStatus::Executing => {
                if !s.looping {
                    self.clear_timer(handle);
                    return false;
                }
                let slot = &mut self.slots[handle.index as usize];
                slot.status = TimerStatus::Paused;
                slot.expire_or_remaining = f64::from(s.rate);
            }
        }
        true
    }

    /// Resumes a paused timer in O(log N).
    pub fn unpause_timer(&mut self, handle: TimerHandle, frame_counter: u64) -> bool {
        let Some(s) = self.slot(handle).copied() else { return false };
        if s.status != TimerStatus::Paused {
            return false;
        }
        let remaining = s.expire_or_remaining.max(0.0);
        if self.has_been_ticked_this_frame(frame_counter) {
            self.next_seq += 1;
            let seq = self.next_seq;
            let expire = self.internal_time + remaining;
            self.active.insert(ActiveKey {
                expire_time: OrderedF64(expire),
                rev_seq: Reverse(seq),
                index: handle.index,
            });
            let slot = &mut self.slots[handle.index as usize];
            slot.status = TimerStatus::Active;
            slot.expire_or_remaining = expire;
            slot.active_seq = seq;
        } else {
            self.next_seq += 1;
            let seq = self.next_seq;
            let slot = &mut self.slots[handle.index as usize];
            slot.status = TimerStatus::Pending;
            slot.expire_or_remaining = remaining;
            slot.active_seq = seq;
            self.pending.push((handle, seq));
        }
        true
    }

    pub fn status(&self, handle: TimerHandle) -> Option<TimerStatus> {
        self.slot(handle).map(|s| s.status)
    }

    pub fn is_timer_active(&self, handle: TimerHandle) -> bool {
        matches!(self.status(handle), Some(TimerStatus::Active | TimerStatus::Executing))
    }

    pub fn is_timer_paused(&self, handle: TimerHandle) -> bool {
        self.status(handle) == Some(TimerStatus::Paused)
    }

    pub fn is_timer_pending(&self, handle: TimerHandle) -> bool {
        self.status(handle) == Some(TimerStatus::Pending)
    }

    pub fn is_timer_exists(&self, handle: TimerHandle) -> bool {
        self.slot(handle).is_some()
    }

    pub fn get_timer_rate(&self, handle: TimerHandle) -> Option<f32> {
        self.slot(handle).map(|s| s.rate)
    }

    pub fn get_timer_remaining(&self, handle: TimerHandle) -> Option<f64> {
        let s = self.slot(handle)?;
        Some(match s.status {
            TimerStatus::Active => s.expire_or_remaining - self.internal_time,
            TimerStatus::Pending | TimerStatus::Paused => s.expire_or_remaining,
            TimerStatus::Executing => 0.0,
        })
    }

    pub fn get_timer_elapsed(&self, handle: TimerHandle) -> Option<f64> {
        let s = self.slot(handle)?;
        let remaining = self.get_timer_remaining(handle)?;
        Some((f64::from(s.rate) - remaining).max(0.0))
    }

    /// Begins a tick step: advances `InternalTime` and returns `false` if already ticked this frame.
    pub fn begin_tick(&mut self, delta_seconds: f32, frame_counter: u64) -> bool {
        if self.last_ticked_frame == Some(frame_counter) {
            return false;
        }
        self.in_tick = true;
        self.internal_time += f64::from(delta_seconds);
        true
    }

    /// Pops the next due active timer (`InternalTime > ExpireTime`), skipping dead weak owners.
    /// Marks the returned timer as `Executing`; caller must call [`Self::finish_executing`] after
    /// invoking its callback.
    pub fn pop_next_due<A: FnMut(ObjectId) -> bool>(&mut self, mut is_alive: A) -> Option<(TimerHandle, Option<ObjectId>, u64)> {
        while let Some(&first) = self.active.first() {
            // Exact Wildcard comparison (`comisd expire, internal_time; jae break`):
            // strict `>` means `equal` does not fire yet and `NaN` stops immediately.
            if self.internal_time.partial_cmp(&first.expire_time.0) != Some(Ordering::Greater) {
                return None;
            }
            self.active.pop_first();
            let slot = self.slots[first.index as usize];
            if !slot.alive || slot.status != TimerStatus::Active {
                continue;
            }
            let handle = TimerHandle { index: first.index, generation: slot.generation };
            if let Some(owner) = slot.owner
                && !is_alive(owner)
            {
                // Owner destroyed without explicit clear: drop silently like FWeakObjectPtr::Get() == null.
                self.slots[first.index as usize].alive = false;
                self.alive_count -= 1;
                self.free_list.push(first.index);
                if let Some(list) = self.by_owner.get_mut(&owner) {
                    list.retain(|&h| h != handle);
                    if list.is_empty() {
                        self.by_owner.remove(&owner);
                    }
                }
                continue;
            }
            self.slots[first.index as usize].status = TimerStatus::Executing;
            self.currently_executing = Some(handle);
            return Some((handle, slot.owner, slot.callback_id));
        }
        None
    }

    /// Finalizes the timer returned by [`Self::pop_next_due`] after its callback completes.
    pub fn finish_executing<A: FnMut(ObjectId) -> bool>(&mut self, handle: TimerHandle, mut is_alive: A) {
        self.currently_executing = None;
        if let Some(post) = self.slot(handle).copied()
            && post.status == TimerStatus::Executing
        {
            let still_alive_owner = post.owner.is_none_or(&mut is_alive);
            if post.looping && still_alive_owner && post.rate > 0.0 {
                // Exact Wildcard behavior (`FTimerManager::Tick @ 0x142714420`): move immediately
                // into the mid-tick `LoopingHeap` as `Active` with `ExpireTime = InternalTime + Rate`
                // so sibling callbacks in the same tick see its rescheduled remaining/elapsed time
                // and can pause or clear it cleanly before it re-enters `active` at `end_tick`.
                let next_expire = self.internal_time + f64::from(post.rate);
                let slot = &mut self.slots[handle.index as usize];
                slot.status = TimerStatus::Active;
                slot.expire_or_remaining = next_expire;
                slot.pending_loop_reinsert = true;
                self.reinsert_looping.push((handle, next_expire));
            } else {
                self.clear_timer(handle);
            }
        }
    }

    /// Ends a tick step: re-inserts fired looping timers, updates `last_ticked_frame`, and
    /// promotes `Pending` timers into `Active`.
    pub fn end_tick(&mut self, frame_counter: u64) {
        let reinserts = std::mem::take(&mut self.reinsert_looping);
        for (handle, next_expire) in reinserts {
            if let Some(s) = self.slot(handle).copied()
                && s.status == TimerStatus::Active
                && s.pending_loop_reinsert
            {
                self.next_seq += 1;
                let seq = self.next_seq;
                self.active.insert(ActiveKey {
                    expire_time: OrderedF64(next_expire),
                    rev_seq: Reverse(seq),
                    index: handle.index,
                });
                let slot = &mut self.slots[handle.index as usize];
                slot.expire_or_remaining = next_expire;
                slot.active_seq = seq;
                slot.pending_loop_reinsert = false;
            }
        }

        self.in_tick = false;
        self.last_ticked_frame = Some(frame_counter);

        let pending = std::mem::take(&mut self.pending);
        for (handle, pend_seq) in pending {
            if let Some(s) = self.slot(handle).copied()
                && s.status == TimerStatus::Pending
                && s.active_seq == pend_seq
            {
                self.next_seq += 1;
                let seq = self.next_seq;
                let expire = s.expire_or_remaining + self.internal_time;
                self.active.insert(ActiveKey {
                    expire_time: OrderedF64(expire),
                    rev_seq: Reverse(seq),
                    index: handle.index,
                });
                let slot = &mut self.slots[handle.index as usize];
                slot.status = TimerStatus::Active;
                slot.expire_or_remaining = expire;
                slot.active_seq = seq;
            }
        }
    }

    /// Advances `InternalTime` by `delta_seconds as f64` and executes all due timers (`InternalTime > ExpireTime`)
    /// in exact Wildcard ASE order, supporting re-entrant `clear_timer`/`pause_timer`/`set_timer` calls
    /// inside `on_fire`. Returns how many timer callbacks fired.
    /// Stock `FTimerManager::Tick`
    pub fn tick<A, F>(
        &mut self,
        delta_seconds: f32,
        frame_counter: u64,
        mut is_alive: A,
        mut on_fire: F,
    ) -> usize
    where
        A: FnMut(ObjectId) -> bool,
        F: FnMut(&mut TimerManager, TimerHandle, Option<ObjectId>, u64),
    {
        if !self.begin_tick(delta_seconds, frame_counter) {
            return 0;
        }
        let mut fired = 0usize;
        while let Some((handle, owner, cb)) = self.pop_next_due(&mut is_alive) {
            on_fire(self, handle, owner, cb);
            self.finish_executing(handle, &mut is_alive);
            fired += 1;
        }
        self.end_tick(frame_counter);
        fired
    }

    /// Approximate heap footprint in bytes.
    pub fn heap_bytes(&self) -> usize {
        let slots = self.slots.capacity() * size_of::<TimerSlot>();
        let free = self.free_list.capacity() * size_of::<u32>();
        let active = self.active.len() * (size_of::<ActiveKey>() + 16);
        let pending = self.pending.capacity() * size_of::<(TimerHandle, u64)>();
        let reinsert = self.reinsert_looping.capacity() * size_of::<(TimerHandle, f64)>();
        let by_owner = self.by_owner.capacity() * (size_of::<ObjectId>() + size_of::<Vec<TimerHandle>>() + 8)
            + self.by_owner.values().map(|v| v.capacity() * size_of::<TimerHandle>()).sum::<usize>();
        slots + free + active + pending + reinsert + by_owner
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Literal reference oracle implementing Wildcard's doubly-linked sorted list (`HeapLinkTimer`
    /// with `hint == null`: walk forward while `node.expire < new.expire`, insert before first
    /// node with `node.expire >= new.expire`, strict `internal_time > expire` due condition).
    struct ReferenceListTimerManager {
        internal_time: f64,
        last_ticked_frame: Option<u64>,
        in_tick: bool,
        active: Vec<(u64, f64, f32, bool, u64)>, // (id, expire, rate, looping, cb)
        pending: Vec<(u64, f64, f32, bool, u64)>,
        paused: Vec<(u64, f64, f32, bool, u64)>,
        next_id: u64,
    }

    impl ReferenceListTimerManager {
        fn new() -> Self {
            Self {
                internal_time: 0.0,
                last_ticked_frame: None,
                in_tick: false,
                active: Vec::new(),
                pending: Vec::new(),
                paused: Vec::new(),
                next_id: 0,
            }
        }

        fn insert_sorted(&mut self, item: (u64, f64, f32, bool, u64)) {
            let pos = self.active.iter().position(|x| x.1 >= item.1).unwrap_or(self.active.len());
            self.active.insert(pos, item);
        }

        fn set(&mut self, rate: f32, looping: bool, first_delay: Option<f32>, frame: u64, cb: u64) -> u64 {
            self.next_id += 1;
            let id = self.next_id;
            let delay = f64::from(first_delay.unwrap_or(rate));
            if !self.in_tick && self.last_ticked_frame == Some(frame) {
                self.insert_sorted((id, self.internal_time + delay, rate, looping, cb));
            } else {
                self.pending.push((id, delay, rate, looping, cb));
            }
            id
        }

        fn clear(&mut self, id: u64) {
            self.active.retain(|x| x.0 != id);
            self.pending.retain(|x| x.0 != id);
            self.paused.retain(|x| x.0 != id);
        }

        fn pause(&mut self, id: u64) {
            if let Some(pos) = self.active.iter().position(|x| x.0 == id) {
                let mut item = self.active.remove(pos);
                item.1 = (item.1 - self.internal_time).max(0.0);
                self.paused.push(item);
            } else if let Some(pos) = self.pending.iter().position(|x| x.0 == id) {
                let item = self.pending.remove(pos);
                self.paused.push(item);
            }
        }

        fn unpause(&mut self, id: u64, frame: u64) {
            if let Some(pos) = self.paused.iter().position(|x| x.0 == id) {
                let mut item = self.paused.remove(pos);
                if !self.in_tick && self.last_ticked_frame == Some(frame) {
                    item.1 += self.internal_time;
                    self.insert_sorted(item);
                } else {
                    self.pending.push(item);
                }
            }
        }

        fn tick(&mut self, dt: f32, frame: u64) -> Vec<u64> {
            if self.last_ticked_frame == Some(frame) {
                return Vec::new();
            }
            self.in_tick = true;
            self.internal_time += f64::from(dt);
            let mut fired = Vec::new();
            let mut reinsert = Vec::new();
            while let Some(&head) = self.active.first() {
                if self.internal_time.partial_cmp(&head.1) != Some(Ordering::Greater) {
                    break;
                }
                self.active.remove(0);
                fired.push(head.4);
                if head.3 && head.2 > 0.0 {
                    reinsert.push((head.0, self.internal_time + f64::from(head.2), head.2, head.3, head.4));
                }
            }
            for item in reinsert {
                self.insert_sorted(item);
            }
            self.in_tick = false;
            self.last_ticked_frame = Some(frame);
            let pend = std::mem::take(&mut self.pending);
            for mut item in pend {
                item.1 += self.internal_time;
                self.insert_sorted(item);
            }
            fired
        }
    }

    /// Deterministic xorshift64* PRNG for zero-dependency property tests.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn range(&mut self, n: usize) -> usize {
            (self.next() as usize) % n
        }
    }

    #[test]
    fn strict_gt_boundary_and_lifo_tie_order_match_wildcard() {
        let mut tm = TimerManager::new();
        // Prime frame 1 so frame 1 is ticked and timers inserted at frame 1 go directly active.
        tm.tick(0.0, 1, |_| true, |_, _, _, _| {});
        let _a = tm.set_timer(None, 2.5, false, None, 1, 1);
        let _b = tm.set_timer(None, 2.5, false, None, 1, 2);
        let _c = tm.set_timer(None, 2.5, false, None, 1, 3);

        // At InternalTime == 2.5: strict `>` means NONE fire yet!
        let mut fired = Vec::new();
        tm.tick(2.5, 2, |_| true, |_, _, _, cb| fired.push(cb));
        assert!(fired.is_empty(), "ExpireTime == InternalTime must not fire yet");

        // Any epsilon past 2.5 fires all three in Wildcard LIFO tie order: 3, 2, 1.
        tm.tick(0.001, 3, |_| true, |_, _, _, cb| fired.push(cb));
        assert_eq!(fired, vec![3, 2, 1]);
    }

    #[test]
    fn reentrant_clear_pause_and_pending_inside_callback() {
        let mut tm = TimerManager::new();
        let h_loop = tm.set_timer(None, 0.5, true, None, 1, 10);
        let h_pause = tm.set_timer(None, 0.5, true, None, 1, 20);
        // Frame 1 promotes pending timers to active (ExpireTime = 0.0 + 0.5 = 0.5).
        tm.tick(0.0, 1, |_| true, |_, _, _, _| {});
        assert!(tm.is_timer_active(h_loop) && tm.is_timer_active(h_pause));

        let mut fired = Vec::new();
        let mut spawned = TimerHandle::INVALID;
        // Frame 2: advance 0.6 -> both expire. Callback 20 runs first (LIFO tie), pauses itself,
        // and sets a next-tick timer; callback 10 clears itself.
        tm.tick(0.6, 2, |_| true, |mgr, h, _, cb| {
            fired.push(cb);
            if cb == 20 {
                assert!(mgr.pause_timer(h));
                spawned = mgr.set_timer_for_next_tick(None, 2, 99);
            } else if cb == 10 {
                assert!(mgr.clear_timer(h));
            }
        });
        assert_eq!(fired, vec![20, 10]);
        assert!(!tm.is_timer_exists(h_loop));
        assert!(tm.is_timer_paused(h_pause));
        assert!(tm.is_timer_active(spawned)); // promoted at end of frame 2

        // Frame 3: spawned next-tick timer fires, paused timer does not.
        fired.clear();
        tm.tick(0.1, 3, |_| true, |_, _, _, cb| fired.push(cb));
        assert_eq!(fired, vec![99]);

        // Unpause h_pause and advance past its remaining rate (0.5 s).
        assert!(tm.unpause_timer(h_pause, 3));
        fired.clear();
        tm.tick(0.6, 4, |_| true, |_, _, _, cb| fired.push(cb));
        assert_eq!(fired, vec![20]);
    }

    #[test]
    fn randomized_tie_heavy_sequences_match_reference_oracle_100_percent() {
        let mut rng = Rng(0xC0FF_EE42_9876_5432);
        let quant_delays = [0.0f32, 0.05, 0.1, 0.1, 0.25, 0.25, 0.5, 1.0];

        for trial in 0..25 {
            let mut fast = TimerManager::new();
            let mut oracle = ReferenceListTimerManager::new();
            let mut handles: Vec<(TimerHandle, u64)> = Vec::new();
            let mut frame = 1u64;
            let mut next_cb = 1u64;

            for _step in 0..300 {
                let op = rng.range(10);
                match op {
                    0..=4 => {
                        // Heavy tie rate: quantized delays + frequent looping timers.
                        let rate = quant_delays[1 + rng.range(quant_delays.len() - 1)];
                        let first = if rng.range(2) == 0 {
                            Some(quant_delays[rng.range(quant_delays.len())])
                        } else {
                            None
                        };
                        let looping = rng.range(3) == 0;
                        let cb = next_cb;
                        next_cb += 1;
                        let fh = fast.set_timer(None, rate, looping, first, frame, cb);
                        let oh = oracle.set(rate, looping, first, frame, cb);
                        handles.push((fh, oh));
                    }
                    5 => {
                        if !handles.is_empty() {
                            let idx = rng.range(handles.len());
                            let (fh, oh) = handles[idx];
                            fast.clear_timer(fh);
                            oracle.clear(oh);
                        }
                    }
                    6 => {
                        if !handles.is_empty() {
                            let idx = rng.range(handles.len());
                            let (fh, oh) = handles[idx];
                            fast.pause_timer(fh);
                            oracle.pause(oh);
                        }
                    }
                    7 => {
                        if !handles.is_empty() {
                            let idx = rng.range(handles.len());
                            let (fh, oh) = handles[idx];
                            fast.unpause_timer(fh, frame);
                            oracle.unpause(oh, frame);
                        }
                    }
                    _ => {
                        let dt = [0.0f32, 0.033333335, 0.05, 0.1, 0.25][rng.range(5)];
                        let mut got = Vec::new();
                        fast.tick(dt, frame, |_| true, |_, _, _, cb| got.push(cb));
                        let want = oracle.tick(dt, frame);
                        assert_eq!(got, want, "trial {trial} frame {frame} dt {dt}: firing order mismatch");
                        frame += 1;
                    }
                }
            }
        }
    }

    #[test]
    fn next_tick_non_looping_pause_and_mid_tick_looping_visibility_match_decompile() {
        // 1. InternalSetTimerForNextTick (@ 0x142713490) inserts directly into Active at InternalTime,
        //    so a next-tick timer registered BEFORE frame 1 fires on frame 1 (dt > 0), not frame 2.
        let mut tm = TimerManager::new();
        let next_h = tm.set_timer_for_next_tick(None, 1, 7);
        assert!(tm.is_timer_active(next_h));
        let mut fired = Vec::new();
        tm.tick(0.033, 1, |_| true, |_, _, _, cb| fired.push(cb));
        assert_eq!(fired, vec![7]);
        assert!(!tm.is_timer_exists(next_h));

        // 2. InternalPauseTimer (@ 0x1427142f0) on a non-looping Executing timer clears it instead
        //    of pausing it, so unpause_timer can never re-fire a one-shot timer.
        let one_shot = tm.set_timer(None, 0.1, false, None, 1, 11);
        let mut pause_ret = true;
        tm.tick(0.2, 2, |_| true, |mgr, h, _, cb| {
            if cb == 11 {
                pause_ret = mgr.pause_timer(h);
            }
        });
        assert!(!pause_ret);
        assert!(!tm.is_timer_exists(one_shot));
        assert!(!tm.unpause_timer(one_shot, 2));

        // 3. Mid-tick LoopingHeap visibility (@ 0x142714420): once looping timer A finishes,
        //    sibling callback B in the SAME tick sees A as Active with remaining == rate and can pause it.
        let h_b = tm.set_timer(None, 0.5, false, None, 2, 200);
        let h_a = tm.set_timer(None, 0.5, true, None, 2, 100); // LIFO tie: A fires before B
        let mut seen_rem = None;
        let mut seen_elapsed = None;
        fired.clear();
        tm.tick(0.6, 3, |_| true, |mgr, _, _, cb| {
            fired.push(cb);
            if cb == 200 {
                assert!(mgr.is_timer_active(h_a));
                seen_rem = mgr.get_timer_remaining(h_a);
                seen_elapsed = mgr.get_timer_elapsed(h_a);
                assert!(mgr.pause_timer(h_a));
            }
        });
        assert_eq!(fired, vec![100, 200]);
        assert!((seen_rem.unwrap() - 0.5).abs() < 1e-6);
        assert!(seen_elapsed.unwrap().abs() < 1e-6);
        assert!(tm.is_timer_paused(h_a));
        assert!(!tm.is_timer_exists(h_b));

        // Because B paused A while it sat in LoopingHeap, A must NOT re-enter active at end_tick.
        fired.clear();
        tm.tick(1.0, 4, |_| true, |_, _, _, cb| fired.push(cb));
        assert!(fired.is_empty());
    }
}
