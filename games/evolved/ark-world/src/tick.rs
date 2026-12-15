//! Exact UE 4.5 tick-group scheduler (`ETickingGroup`, `FTickFunction`, prerequisite edges,
//! deterministic topological ordering, effective-group promotion, and `TickInterval` accumulation).

use crate::store::ObjectId;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::mem::size_of;

/// Exact UE 4.5 `ETickingGroup` execution phases per world tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum TickGroup {
    PrePhysics = 0,
    StartPhysics = 1,
    DuringPhysics = 2,
    EndPhysics = 3,
    PostPhysics = 4,
    PostUpdateWork = 5,
}

impl TickGroup {
    pub const COUNT: usize = 6;
    pub const ALL: [TickGroup; Self::COUNT] = [
        TickGroup::PrePhysics,
        TickGroup::StartPhysics,
        TickGroup::DuringPhysics,
        TickGroup::EndPhysics,
        TickGroup::PostPhysics,
        TickGroup::PostUpdateWork,
    ];

    pub const fn as_index(self) -> usize {
        self as usize
    }
}

/// Generational handle to a registered tick function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TickId {
    pub index: u32,
    pub generation: u32,
}

/// Configuration for registering a tick function on a target object.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TickConfig {
    pub target: ObjectId,
    pub group: TickGroup,
    pub enabled: bool,
    pub tick_even_when_paused: bool,
    /// Seconds between ticks (`<= 0.0` means tick every frame).
    pub tick_interval: f32,
    /// Caller-defined subsystem/kind tag (e.g., actor tick vs component tick).
    pub tag: u32,
}

impl TickConfig {
    pub fn new(target: ObjectId, group: TickGroup) -> Self {
        Self {
            target,
            group,
            enabled: true,
            tick_even_when_paused: false,
            tick_interval: 0.0,
            tag: 0,
        }
    }
}

#[derive(Clone, Debug)]
struct TickSlot {
    generation: u32,
    alive: bool,
    target: ObjectId,
    group: TickGroup,
    enabled: bool,
    tick_even_when_paused: bool,
    tick_interval: f32,
    /// Accumulated elapsed time when `tick_interval > 0.0`.
    accumulated_dt: f32,
    tag: u32,
    registration_seq: u64,
    /// Indices of prerequisite tick functions that must run before this slot.
    prereqs: Vec<u32>,
    /// Indices of dependent tick functions waiting on this slot.
    dependents: Vec<u32>,
}

/// Deterministic UE 4.5 tick-group scheduler with prerequisite DAG compilation.
#[derive(Clone, Debug, Default)]
pub struct TickScheduler {
    slots: Vec<TickSlot>,
    free_list: Vec<u32>,
    alive_count: usize,
    next_seq: u64,
    by_target: HashMap<ObjectId, Vec<TickId>>,
    /// Cached per-group execution order (slot indices), rebuilt lazily only when topology changes.
    compiled: [Vec<u32>; TickGroup::COUNT],
    dirty: bool,
}

impl TickScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.alive_count
    }

    pub fn is_empty(&self) -> bool {
        self.alive_count == 0
    }

    #[inline]
    fn slot(&self, id: TickId) -> Option<&TickSlot> {
        let s = self.slots.get(id.index as usize)?;
        (s.alive && s.generation == id.generation).then_some(s)
    }

    #[inline]
    fn slot_mut(&mut self, id: TickId) -> Option<&mut TickSlot> {
        let s = self.slots.get_mut(id.index as usize)?;
        (s.alive && s.generation == id.generation).then_some(s)
    }

    pub fn is_registered(&self, id: TickId) -> bool {
        self.slot(id).is_some()
    }

    /// Registers a tick function and returns its handle.
    pub fn register(&mut self, cfg: TickConfig) -> TickId {
        self.next_seq += 1;
        let seq = self.next_seq;
        let (index, generation) = if let Some(idx) = self.free_list.pop() {
            let next_gen = self.slots[idx as usize].generation.wrapping_add(1).max(1);
            (idx, next_gen)
        } else {
            let idx = u32::try_from(self.slots.len()).expect("tick count fits in u32");
            self.slots.push(TickSlot {
                generation: 1,
                alive: false,
                target: ObjectId::NONE,
                group: TickGroup::PrePhysics,
                enabled: false,
                tick_even_when_paused: false,
                tick_interval: 0.0,
                accumulated_dt: 0.0,
                tag: 0,
                registration_seq: 0,
                prereqs: Vec::new(),
                dependents: Vec::new(),
            });
            (idx, 1)
        };
        let slot = &mut self.slots[index as usize];
        slot.generation = generation;
        slot.alive = true;
        slot.target = cfg.target;
        slot.group = cfg.group;
        slot.enabled = cfg.enabled;
        slot.tick_even_when_paused = cfg.tick_even_when_paused;
        slot.tick_interval = if cfg.tick_interval.is_finite() && cfg.tick_interval > 0.0 {
            cfg.tick_interval
        } else {
            0.0
        };
        slot.accumulated_dt = 0.0;
        slot.tag = cfg.tag;
        slot.registration_seq = seq;
        slot.prereqs.clear();
        slot.dependents.clear();

        let id = TickId { index, generation };
        self.by_target.entry(cfg.target).or_default().push(id);
        self.alive_count += 1;
        self.dirty = true;
        id
    }

    /// Unregisters a tick function and detaches all its prerequisite edges.
    pub fn unregister(&mut self, id: TickId) -> bool {
        let Some(s) = self.slot(id) else { return false };
        let target = s.target;
        let prereqs = s.prereqs.clone();
        let dependents = s.dependents.clone();

        for p in prereqs {
            if let Some(ps) = self.slots.get_mut(p as usize) {
                ps.dependents.retain(|&x| x != id.index);
            }
        }
        for d in dependents {
            if let Some(ds) = self.slots.get_mut(d as usize) {
                ds.prereqs.retain(|&x| x != id.index);
            }
        }
        if let Some(list) = self.by_target.get_mut(&target) {
            list.retain(|&x| x != id);
            if list.is_empty() {
                self.by_target.remove(&target);
            }
        }
        let slot = &mut self.slots[id.index as usize];
        slot.alive = false;
        slot.prereqs.clear();
        slot.dependents.clear();
        self.free_list.push(id.index);
        self.alive_count -= 1;
        self.dirty = true;
        true
    }

    /// Unregisters every tick function targeting `target`. Returns how many were removed.
    pub fn unregister_object(&mut self, target: ObjectId) -> usize {
        let Some(ids) = self.by_target.remove(&target) else {
            return 0;
        };
        let mut removed = 0;
        for id in ids {
            if self.unregister(id) {
                removed += 1;
            }
        }
        removed
    }

    pub fn set_enabled(&mut self, id: TickId, enabled: bool) -> bool {
        let Some(s) = self.slot_mut(id) else { return false };
        s.enabled = enabled;
        true
    }

    pub fn set_group(&mut self, id: TickId, group: TickGroup) -> bool {
        let Some(s) = self.slot_mut(id) else { return false };
        if s.group != group {
            s.group = group;
            self.dirty = true;
        }
        true
    }

    pub fn set_interval(&mut self, id: TickId, interval: f32) -> bool {
        let Some(s) = self.slot_mut(id) else { return false };
        s.tick_interval = if interval.is_finite() && interval > 0.0 { interval } else { 0.0 };
        true
    }

    /// Declares that `prereq` must execute before `dependent`.
    /// Rejects self-edges and cycles with `Err(...)`. Cross-group prerequisites promote
    /// `dependent`'s effective group to at least `prereq`'s effective group (UE 4.5 rule).
    pub fn add_prerequisite(&mut self, prereq: TickId, dependent: TickId) -> Result<(), String> {
        if prereq == dependent {
            return Err("tick function cannot depend on itself".into());
        }
        if !self.is_registered(prereq) || !self.is_registered(dependent) {
            return Err("cannot add prerequisite between unregistered tick functions".into());
        }
        if self.slots[dependent.index as usize].prereqs.contains(&prereq.index) {
            return Ok(());
        }
        // Check if `prereq` is reachable from `dependent` (adding edge would form a cycle).
        if self.is_reachable(dependent.index, prereq.index) {
            return Err("adding prerequisite would create a tick dependency cycle".into());
        }
        self.slots[dependent.index as usize].prereqs.push(prereq.index);
        self.slots[prereq.index as usize].dependents.push(dependent.index);
        self.dirty = true;
        Ok(())
    }

    pub fn remove_prerequisite(&mut self, prereq: TickId, dependent: TickId) -> bool {
        if !self.is_registered(prereq) || !self.is_registered(dependent) {
            return false;
        }
        let before = self.slots[dependent.index as usize].prereqs.len();
        self.slots[dependent.index as usize].prereqs.retain(|&x| x != prereq.index);
        self.slots[prereq.index as usize].dependents.retain(|&x| x != dependent.index);
        let removed = self.slots[dependent.index as usize].prereqs.len() != before;
        if removed {
            self.dirty = true;
        }
        removed
    }

    fn is_reachable(&self, start: u32, goal: u32) -> bool {
        let mut stack = vec![start];
        let mut visited = vec![false; self.slots.len()];
        while let Some(u) = stack.pop() {
            if u == goal {
                return true;
            }
            if visited[u as usize] {
                continue;
            }
            visited[u as usize] = true;
            for &v in &self.slots[u as usize].dependents {
                if self.slots[v as usize].alive && !visited[v as usize] {
                    stack.push(v);
                }
            }
        }
        false
    }

    /// Compiles the deterministic topological execution plan across all 6 tick groups.
    pub fn compile(&mut self) {
        if !self.dirty {
            return;
        }
        for bucket in &mut self.compiled {
            bucket.clear();
        }
        let n = self.slots.len();
        let mut indegree = vec![0u32; n];
        let mut eff_group = vec![0u8; n];
        // Min-heap keyed by `(effective_group, registration_seq, slot_index)` for strict determinism.
        let mut ready: BinaryHeap<Reverse<(u8, u64, u32)>> = BinaryHeap::new();

        for (i, s) in self.slots.iter().enumerate() {
            if !s.alive {
                continue;
            }
            eff_group[i] = s.group as u8;
            let deg = s.prereqs.iter().filter(|&&p| self.slots[p as usize].alive).count() as u32;
            indegree[i] = deg;
            if deg == 0 {
                ready.push(Reverse((eff_group[i], s.registration_seq, i as u32)));
            }
        }

        while let Some(Reverse((g, _seq, u))) = ready.pop() {
            let group_idx = (g as usize).min(TickGroup::COUNT - 1);
            self.compiled[group_idx].push(u);
            for &v in &self.slots[u as usize].dependents {
                let vi = v as usize;
                if !self.slots[vi].alive {
                    continue;
                }
                if eff_group[vi] < g {
                    eff_group[vi] = g;
                }
                indegree[vi] -= 1;
                if indegree[vi] == 0 {
                    ready.push(Reverse((eff_group[vi], self.slots[vi].registration_seq, v)));
                }
            }
        }
        self.dirty = false;
    }

    /// Returns the compiled deterministic execution order of `TickId`s for `group`.
    pub fn planned_order(&mut self, group: TickGroup) -> Vec<TickId> {
        self.compile();
        self.compiled[group.as_index()]
            .iter()
            .filter_map(|&idx| {
                let s = &self.slots[idx as usize];
                s.alive.then_some(TickId { index: idx, generation: s.generation })
            })
            .collect()
    }

    /// Executes one UE 4.5 `TickGroup`, invoking `on_tick(tick_id, target, tag, effective_dt)`
    /// for each eligible enabled tick function whose target passes `is_active`.
    /// Returns the number of tick functions executed.
    pub fn run_group<F, A>(
        &mut self,
        group: TickGroup,
        delta_seconds: f32,
        paused: bool,
        mut is_active: A,
        mut on_tick: F,
    ) -> usize
    where
        A: FnMut(ObjectId) -> bool,
        F: FnMut(TickId, ObjectId, u32, f32),
    {
        self.compile();
        // Copy indices out only if needed? Taking the Vec temporarily avoids heap allocation
        // and lets callbacks inspect/query cleanly.
        let order = std::mem::take(&mut self.compiled[group.as_index()]);
        let mut ran = 0usize;
        for &idx in &order {
            let Some(s) = self.slots.get_mut(idx as usize) else { continue };
            if !s.alive || !s.enabled {
                continue;
            }
            if paused && !s.tick_even_when_paused {
                continue;
            }
            let target = s.target;
            if !is_active(target) {
                continue;
            }
            let eff_dt = if s.tick_interval > 0.0 {
                s.accumulated_dt += delta_seconds;
                if s.accumulated_dt + 1e-6 < s.tick_interval {
                    continue;
                }
                let dt = s.accumulated_dt;
                s.accumulated_dt = 0.0;
                dt
            } else {
                delta_seconds
            };
            let id = TickId { index: idx, generation: s.generation };
            let tag = s.tag;
            on_tick(id, target, tag, eff_dt);
            ran += 1;
        }
        // Restore the compiled slice unless the topology was invalidated during execution.
        if !self.dirty {
            self.compiled[group.as_index()] = order;
        }
        ran
    }

    /// Approximate heap footprint in bytes.
    pub fn heap_bytes(&self) -> usize {
        let slots = self.slots.capacity() * size_of::<TickSlot>()
            + self.slots.iter().map(|s| (s.prereqs.capacity() + s.dependents.capacity()) * size_of::<u32>()).sum::<usize>();
        let free = self.free_list.capacity() * size_of::<u32>();
        let compiled: usize = self.compiled.iter().map(|v| v.capacity() * size_of::<u32>()).sum();
        let map = self.by_target.capacity() * (size_of::<ObjectId>() + size_of::<Vec<TickId>>() + 8)
            + self.by_target.values().map(|v| v.capacity() * size_of::<TickId>()).sum::<usize>();
        slots + free + compiled + map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(i: u32) -> ObjectId {
        ObjectId { index: i, generation: 1 }
    }

    #[test]
    fn groups_prerequisites_promotion_and_intervals_match_ue45() {
        let mut sched = TickScheduler::new();
        let a = sched.register(TickConfig::new(obj(1), TickGroup::PrePhysics));
        let b = sched.register(TickConfig::new(obj(2), TickGroup::PrePhysics));
        let c = sched.register(TickConfig::new(obj(3), TickGroup::PostPhysics));
        // Force B to run before A within PrePhysics.
        sched.add_prerequisite(b, a).unwrap();
        // Force C (PostPhysics) to run before B (PrePhysics) -> promotes B and A to PostPhysics!
        sched.add_prerequisite(c, b).unwrap();
        // Cycle detection rejects A -> C.
        assert!(sched.add_prerequisite(a, c).is_err());

        let mut log = Vec::new();
        for g in TickGroup::ALL {
            sched.run_group(g, 1.0 / 30.0, false, |_| true, |id, _t, _tag, _dt| log.push((g, id)));
        }
        assert_eq!(log, vec![
            (TickGroup::PostPhysics, c),
            (TickGroup::PostPhysics, b),
            (TickGroup::PostPhysics, a),
        ]);

        // Tick interval: 0.1 s at 30 Hz fires every 3 ticks with accumulated ~0.1 s delta.
        let mut slow_cfg = TickConfig::new(obj(4), TickGroup::DuringPhysics);
        slow_cfg.tick_interval = 0.1;
        let slow = sched.register(slow_cfg);
        let mut fired_dts = Vec::new();
        for _ in 0..6 {
            sched.run_group(TickGroup::DuringPhysics, 1.0 / 30.0, false, |_| true, |id, _, _, dt| {
                if id == slow {
                    fired_dts.push(dt);
                }
            });
        }
        assert_eq!(fired_dts.len(), 2);
        assert!((fired_dts[0] - 0.1).abs() < 1e-5);
    }
}
