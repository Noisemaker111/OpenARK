//! Shared per-block single-flight for overlapping origin reads.
//!
//! One claim per `(file_id, block_idx)` cache key. The first caller to claim a
//! key becomes its leader and fetches it; concurrent callers for the same key
//! wait on that key's slot instead of paying a second network fetch. Callers
//! whose batch partially overlaps a leader's claim only the disjoint rest,
//! fetch that rest *before* waiting, and complete their own claims before
//! waiting on anyone else's. That ordering is what makes reversed overlapping
//! batches deadlock-free: nobody holds a claim while blocked on another
//! leader, so no wait cycle can form.
//!
//! No lock is held while waiting or fetching: the registry lock only guards
//! map inserts/removals, and each slot lock only guards its state word.
//! Completed slots carry no payload (followers re-read the block cache, which
//! the leader populates before signalling `Done`) and are removed from the
//! map before waiters are woken, so memory stays bounded by the number of
//! distinct blocks concurrently in flight. A leader that fails, is dropped,
//! or unwinds frees its claims as `Failed`; one woken follower then reclaims
//! the key and retries. `close()` (client shutdown) aborts every slot and
//! rejects new claims.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotState {
    InFlight,
    Done,
    Failed,
    Aborted,
}

pub(super) struct FlightSlot {
    state: Mutex<SlotState>,
    cvar: Condvar,
    waiters: AtomicUsize,
}

impl FlightSlot {
    fn new() -> Self {
        Self {
            state: Mutex::new(SlotState::InFlight),
            cvar: Condvar::new(),
            waiters: AtomicUsize::new(0),
        }
    }

    fn finish(&self, terminal: SlotState) {
        let mut state = lock(&self.state);
        if *state == SlotState::InFlight {
            *state = terminal;
        }
        drop(state);
        self.cvar.notify_all();
    }
}

struct Inner {
    slots: HashMap<u64, Arc<FlightSlot>>,
    closed: bool,
}

pub(super) struct FlightRegistry {
    inner: Mutex<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking leader must still free its claims from `Drop`; recovering
    // the poisoned guard keeps that path (and every waiter) working.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn shutdown_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "origin client is shut down")
}

impl FlightRegistry {
    pub(super) fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                slots: HashMap::new(),
                closed: false,
            }),
        }
    }

    /// Partitions `keys` into keys this caller now leads and keys already in
    /// flight under another leader. Duplicate keys claim once. Errs once the
    /// registry is closed.
    pub(super) fn claim(self: &Arc<Self>, keys: &[u64]) -> io::Result<FlightClaim> {
        let mut owned: Vec<(u64, Arc<FlightSlot>)> = Vec::new();
        let mut waiting: Vec<Arc<FlightSlot>> = Vec::new();
        {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return Err(shutdown_error());
            }
            let mut seen = std::collections::HashSet::with_capacity(keys.len());
            for &key in keys {
                if !seen.insert(key) {
                    continue;
                }
                if let Some(slot) = inner.slots.get(&key) {
                    waiting.push(Arc::clone(slot));
                } else {
                    let slot = Arc::new(FlightSlot::new());
                    inner.slots.insert(key, Arc::clone(&slot));
                    owned.push((key, slot));
                }
            }
        }
        Ok(FlightClaim {
            registry: Arc::clone(self),
            owned,
            waiting,
        })
    }

    /// Aborts every in-flight slot, wakes all waiters, and rejects new claims.
    /// Idempotent; leaders completing afterwards are no-ops.
    pub(super) fn close(&self) {
        let drained: Vec<Arc<FlightSlot>> = {
            let mut inner = lock(&self.inner);
            inner.closed = true;
            inner.slots.drain().map(|(_, slot)| slot).collect()
        };
        for slot in drained {
            slot.finish(SlotState::Aborted);
        }
    }

    #[cfg(test)]
    pub(super) fn is_closed(&self) -> bool {
        lock(&self.inner).closed
    }

    fn remove_if_same(&self, key: u64, slot: &Arc<FlightSlot>) {
        let mut inner = lock(&self.inner);
        if inner.slots.get(&key).map(Arc::as_ptr) == Some(Arc::as_ptr(slot)) {
            inner.slots.remove(&key);
        }
    }

    #[cfg(test)]
    pub(super) fn inflight_len(&self) -> usize {
        lock(&self.inner).slots.len()
    }

    #[cfg(test)]
    pub(super) fn waiter_count(&self, key: u64) -> usize {
        let slot = lock(&self.inner).slots.get(&key).cloned();
        slot.map(|s| s.waiters.load(Ordering::SeqCst)).unwrap_or(0)
    }
}

/// Claims held by one leader batch. Dropping the claim without completing a
/// key fails that key (early return, `?`, or unwind), so claims cannot leak.
pub(super) struct FlightClaim {
    registry: Arc<FlightRegistry>,
    owned: Vec<(u64, Arc<FlightSlot>)>,
    waiting: Vec<Arc<FlightSlot>>,
}

impl FlightClaim {
    pub(super) fn owned_keys(&self) -> Vec<u64> {
        self.owned.iter().map(|(k, _)| *k).collect()
    }

    pub(super) fn has_owned(&self) -> bool {
        !self.owned.is_empty()
    }

    /// Waits for every slot this batch did not claim itself. Must only be
    /// called after this batch's own claims are completed (or dropped, when
    /// it claimed nothing) — validating on the woken state alone keeps waiters
    /// from spinning on a failed leader: `Done`/`Failed` both return `Ok`
    /// for the caller to re-check the cache and re-claim, while `Aborted`
    /// (shutdown) is an error.
    pub(super) fn wait_for_waiting(&self, shutdown: &AtomicBool) -> io::Result<()> {
        for slot in &self.waiting {
            slot.waiters.fetch_add(1, Ordering::SeqCst);
            let result = {
                let mut state = lock(&slot.state);
                loop {
                    match *state {
                        // The guard is held across check-and-wait, and a
                        // finisher must take it to set the terminal state
                        // before notifying, so no wakeup can be lost.
                        SlotState::InFlight => {
                            if shutdown.load(Ordering::Acquire) {
                                break Err(shutdown_error());
                            }
                            state = slot.cvar.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                        terminal => break Self::wait_outcome(terminal),
                    }
                }
            };
            slot.waiters.fetch_sub(1, Ordering::SeqCst);
            result?;
        }
        Ok(())
    }

    fn wait_outcome(state: SlotState) -> io::Result<()> {
        match state {
            SlotState::Aborted => Err(shutdown_error()),
            _ => Ok(()),
        }
    }

    /// Marks `keys` (that this claim owns) `Done` and frees them. Call only
    /// after those blocks are in the cache followers will re-read.
    pub(super) fn complete_success(&mut self, keys: &[u64]) {
        let finishing = self.take(keys);
        self.finish_all(finishing, SlotState::Done);
    }

    /// Marks every still-owned key `Failed` and frees it, waking followers to
    /// retry as the next leader.
    pub(super) fn fail_remaining(&mut self) {
        let finishing = std::mem::take(&mut self.owned);
        self.finish_all(finishing, SlotState::Failed);
    }

    fn take(&mut self, keys: &[u64]) -> Vec<(u64, Arc<FlightSlot>)> {
        if self.owned.iter().map(|(key, _)| key).eq(keys.iter()) {
            return std::mem::take(&mut self.owned);
        }
        let completed: std::collections::HashSet<_> = keys.iter().copied().collect();
        let mut finishing = Vec::new();
        let mut rest = Vec::with_capacity(self.owned.len());
        for (key, slot) in self.owned.drain(..) {
            if completed.contains(&key) {
                finishing.push((key, slot));
            } else {
                rest.push((key, slot));
            }
        }
        self.owned = rest;
        finishing
    }

    fn finish_all(&self, finishing: Vec<(u64, Arc<FlightSlot>)>, terminal: SlotState) {
        // Free the map entry before waking anyone, so a woken follower's
        // re-claim never sees its own just-finished slot still registered.
        for (key, slot) in &finishing {
            self.registry.remove_if_same(*key, slot);
        }
        for (_, slot) in finishing {
            slot.finish(terminal);
        }
    }
}

impl Drop for FlightClaim {
    fn drop(&mut self) {
        if !self.owned.is_empty() {
            self.fail_remaining();
        }
    }
}
