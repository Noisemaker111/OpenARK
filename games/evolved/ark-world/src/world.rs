//! Unified native UE 4.5 / ASE `World` runtime combining `ObjectStore`, `NameTable`,
//! `TickScheduler`, `TimerManager`, `WorldClock`, `SaveEnvelope`, and `PackageRegistry`.

use crate::clock::{HIGH_DT, STOCK_DT, WorldClock};
use crate::memory::MemoryBreakdown;
use crate::names::NameTable;
use crate::package_loader::PackageRegistry;
use crate::save_loader::{LoadStats, SaveEnvelope, SaveLoader};
use crate::store::{ObjectDesc, ObjectId, ObjectStore};
use crate::tick::{TickConfig, TickGroup, TickId, TickScheduler};
use crate::timer::{TimerHandle, TimerManager};
use std::path::Path;

/// Per-frame telemetry returned by [`World::tick`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TickReport {
    pub frame_counter: u64,
    pub world_time_seconds: f64,
    pub delta_seconds: f32,
    pub ticks_per_group: [usize; TickGroup::COUNT],
    pub timers_fired: usize,
    pub objects_destroyed: usize,
}

impl TickReport {
    pub fn total_ticks_executed(&self) -> usize {
        self.ticks_per_group.iter().sum()
    }
}

/// Callback interface for stepping [`World::tick_with`] without heap closures or trait-object boxing.
pub trait TickHandler {
    fn on_tick(&mut self, world: &mut World, group: TickGroup, tick_id: TickId, target: ObjectId, tag: u32, delta_seconds: f32) {
        let _ = (world, group, tick_id, target, tag, delta_seconds);
    }

    fn on_timer(&mut self, world: &mut World, handle: TimerHandle, owner: Option<ObjectId>, callback_id: u64) {
        let _ = (world, handle, owner, callback_id);
    }
}

/// No-op handler used by [`World::tick`].
pub struct NoopHandler;
impl TickHandler for NoopHandler {}

/// Standalone native UE 4.5 / ASE world runtime.
#[derive(Clone, Debug)]
pub struct World {
    names: NameTable,
    objects: ObjectStore,
    scheduler: TickScheduler,
    timers: TimerManager,
    clock: WorldClock,
    envelope: SaveEnvelope,
    packages: PackageRegistry,
    spawn_counter: i32,
}

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

impl World {
    pub fn new() -> Self {
        Self {
            names: NameTable::new(),
            objects: ObjectStore::new(),
            scheduler: TickScheduler::new(),
            timers: TimerManager::new(),
            clock: WorldClock::new(),
            envelope: SaveEnvelope::default(),
            packages: PackageRegistry::new(),
            spawn_counter: 0,
        }
    }

    pub(crate) fn from_parts(names: NameTable, objects: ObjectStore, clock: WorldClock, envelope: SaveEnvelope) -> Self {
        Self {
            names,
            objects,
            scheduler: TickScheduler::new(),
            timers: TimerManager::new(),
            clock,
            envelope,
            packages: PackageRegistry::new(),
            spawn_counter: 0,
        }
    }

    /// Loads a `.ark` v9 save file into a new `World`.
    pub fn load_save_file(path: &Path) -> Result<(Self, LoadStats), String> {
        SaveLoader::load_file(path)
    }

    /// Loads raw `.ark` v9 bytes into a new `World`.
    pub fn load_save_bytes(bytes: &[u8]) -> Result<(Self, LoadStats), String> {
        SaveLoader::load_bytes(bytes)
    }

    /// Exports this world back to `.ark` v9 bytes (byte-identical when unticked & unmutated).
    pub fn export_save_bytes(&self) -> Vec<u8> {
        SaveLoader::export_bytes(self)
    }

    /// Exports this world as an `ark_save::Save`.
    pub fn export_save(&self) -> ark_save::Save {
        SaveLoader::export_save(self)
    }

    pub fn names(&self) -> &NameTable {
        &self.names
    }

    pub fn names_mut(&mut self) -> &mut NameTable {
        &mut self.names
    }

    pub fn objects(&self) -> &ObjectStore {
        &self.objects
    }

    pub fn objects_mut(&mut self) -> &mut ObjectStore {
        &mut self.objects
    }

    pub fn scheduler(&self) -> &TickScheduler {
        &self.scheduler
    }

    pub fn scheduler_mut(&mut self) -> &mut TickScheduler {
        &mut self.scheduler
    }

    pub fn timers(&self) -> &TimerManager {
        &self.timers
    }

    pub fn timers_mut(&mut self) -> &mut TimerManager {
        &mut self.timers
    }

    pub fn clock(&self) -> &WorldClock {
        &self.clock
    }

    pub fn clock_mut(&mut self) -> &mut WorldClock {
        &mut self.clock
    }

    pub fn envelope(&self) -> &SaveEnvelope {
        &self.envelope
    }

    pub fn packages(&self) -> &PackageRegistry {
        &self.packages
    }

    pub fn packages_mut(&mut self) -> &mut PackageRegistry {
        &mut self.packages
    }

    /// Spawns a new actor in the world at `location` (`[x, y, z, pitch, yaw, roll]`).
    /// If `PackageRegistry` holds a cooked Class Default Object (CDO) for `class_name`, its
    /// default properties are applied automatically.
    /// Stock `UWorld::SpawnActor`
    pub fn spawn_actor(&mut self, class_name: &str, location: [f32; 6]) -> ObjectId {
        self.spawn_counter += 1;
        let class_ref = self.names.intern(class_name);
        let inst_ref = self.names.intern_with_instance(class_name, self.spawn_counter);
        let mut desc = ObjectDesc::actor(class_ref, inst_ref, location);
        if let Some(cdo) = self.packages.cdo(class_name).cloned() {
            for p in &cdo.properties {
                if let Some(tagged) = p.to_tagged_property(&mut self.names) {
                    desc.properties.push(tagged);
                }
            }
        }
        self.objects.insert(&self.names, desc)
    }

    /// Spawns a component owned by `owner`, automatically linking it in the parent/child hierarchy.
    pub fn spawn_component(&mut self, owner: ObjectId, class_name: &str, component_name: &str) -> Option<ObjectId> {
        if !self.objects.is_active(owner) {
            return None;
        }
        let class_ref = self.names.intern(class_name);
        let comp_ref = self.names.intern(component_name);
        let mut chain = vec![comp_ref];
        if let Some(owner_names) = self.objects.names_of(owner) {
            chain.extend_from_slice(owner_names);
        }
        let mut desc = ObjectDesc::object(class_ref, chain);
        if let Some(cdo) = self.packages.cdo(class_name).cloned() {
            for p in &cdo.properties {
                if let Some(tagged) = p.to_tagged_property(&mut self.names) {
                    desc.properties.push(tagged);
                }
            }
        }
        let id = self.objects.insert(&self.names, desc);
        self.objects.set_outer(id, owner);
        Some(id)
    }

    /// Marks an object (and recursively its owned components) for destruction at the end of the tick,
    /// immediately unregistering its tick functions (`UWorld::DestroyActor @ 0x1425c9710`).
    pub fn destroy(&mut self, id: ObjectId) -> bool {
        let mut marked = Vec::new();
        if !self.objects.mark_pending_kill_collect(id, &mut marked) {
            return false;
        }
        for obj in marked {
            self.scheduler.unregister_object(obj);
        }
        true
    }

    /// Registers a tick function targeting `cfg.target`.
    pub fn register_tick(&mut self, cfg: TickConfig) -> TickId {
        self.scheduler.register(cfg)
    }

    /// Schedules a timer using the current world `FrameCounter`.
    pub fn set_timer(
        &mut self,
        owner: Option<ObjectId>,
        rate: f32,
        looping: bool,
        first_delay: Option<f32>,
        callback_id: u64,
    ) -> TimerHandle {
        self.timers.set_timer(owner, rate, looping, first_delay, self.clock.frame_counter(), callback_id)
    }

    /// Schedules a one-shot timer for the next tick using the current world `FrameCounter`.
    pub fn set_timer_for_next_tick(&mut self, owner: Option<ObjectId>, callback_id: u64) -> TimerHandle {
        self.timers.set_timer_for_next_tick(owner, self.clock.frame_counter(), callback_id)
    }

    /// Convenience helper to edit a float property on `id`.
    pub fn set_prop_f32(&mut self, id: ObjectId, prop_name: &str, value: f32) -> bool {
        self.objects.set_f32(id, &mut self.names, prop_name, value)
    }

    /// Convenience helper to read a float property on `id`.
    pub fn get_prop_f32(&self, id: ObjectId, prop_name: &str) -> Option<f32> {
        self.objects.get_f32(id, &self.names, prop_name)
    }

    /// Convenience helper to edit a string property on `id`.
    pub fn set_prop_str(&mut self, id: ObjectId, prop_name: &str, value: &str) -> bool {
        self.objects.set_str(id, &mut self.names, prop_name, value)
    }

    /// Convenience helper to read a string property on `id`.
    pub fn get_prop_str(&self, id: ObjectId, prop_name: &str) -> Option<String> {
        self.objects.get_str(id, &self.names, prop_name)
    }

    /// Flushes all pending-kill objects, cleaning up their tick functions and timers.
    pub fn flush_pending_kill(&mut self) -> usize {
        let destroyed = self.objects.flush_pending_kill(&self.names);
        for &id in &destroyed {
            self.scheduler.unregister_object(id);
            self.timers.clear_all_timers_for_object(id);
        }
        destroyed.len()
    }

    /// Advances the world by one stock 30 Hz frame (`1/30` s).
    pub fn tick_30hz(&mut self) -> TickReport {
        self.tick(STOCK_DT)
    }

    /// Advances the world by one 120 Hz frame (`1/120` s).
    pub fn tick_120hz(&mut self) -> TickReport {
        self.tick(HIGH_DT)
    }

    /// Advances the world by `delta_seconds` with a no-op handler.
    /// Stock `UWorld::Tick`
    pub fn tick(&mut self, delta_seconds: f32) -> TickReport {
        let mut noop = NoopHandler;
        self.tick_with(delta_seconds, &mut noop)
    }

    /// Executes one full UE 4.5 / Wildcard `UWorld::Tick` (`0x1425d0180`) cycle:
    /// 1. Advance `WorldClock` (`FrameCounter`, `WorldTimeSeconds`, `AudioTimeSeconds`).
    /// 2. `TG_PrePhysics` -> `TG_StartPhysics` -> `TG_DuringPhysics` -> `TG_EndPhysics` -> `TG_PostPhysics`.
    /// 3. `FTimerManager::Tick(dt)` (runs after `TG_PostPhysics` and before `TG_PostUpdateWork` in
    ///    standard `UWorld::Tick @ 0x1425d0180`; skipped when paused).
    /// 4. `TG_PostUpdateWork`.
    /// 5. Flush pending-kill objects (removing any remaining tick functions & timers).
    ///
    /// When paused, `tick_even_when_paused` tick functions still receive the dilated
    /// `pause_delta_seconds` (`FTickTaskManager::RunPauseFrame @ 0x14270e1a0`) while
    /// `WorldTimeSeconds` and `TickReport.delta_seconds` remain `0.0`.
    pub fn tick_with<H: TickHandler>(&mut self, raw_delta_seconds: f32, handler: &mut H) -> TickReport {
        let dt = self.clock.advance(raw_delta_seconds);
        let frame = self.clock.frame_counter();
        let paused = self.clock.is_paused();
        let tick_dt = if paused { self.clock.pause_delta_seconds() } else { dt };
        let mut ticks_per_group = [0usize; TickGroup::COUNT];

        // Phase 1: PrePhysics through PostPhysics (`UWorld::Tick @ 0x1425d0180`).
        for g in [
            TickGroup::PrePhysics,
            TickGroup::StartPhysics,
            TickGroup::DuringPhysics,
            TickGroup::EndPhysics,
            TickGroup::PostPhysics,
        ] {
            ticks_per_group[g.as_index()] = self.run_tick_group(g, tick_dt, paused, handler);
        }

        // Phase 2: FTimerManager::Tick (after TG_PostPhysics, before TG_PostUpdateWork; frozen when paused).
        let timers_fired = if paused { 0 } else { self.run_timers(dt, frame, handler) };

        // Phase 3: PostUpdateWork.
        ticks_per_group[TickGroup::PostUpdateWork.as_index()] =
            self.run_tick_group(TickGroup::PostUpdateWork, tick_dt, paused, handler);

        // Phase 4: Pending-kill cleanup at end of frame.
        let objects_destroyed = self.flush_pending_kill();

        TickReport {
            frame_counter: frame,
            world_time_seconds: self.clock.world_time_seconds(),
            delta_seconds: dt,
            ticks_per_group,
            timers_fired,
            objects_destroyed,
        }
    }

    /// Stock `UWorld::RunTickGroup`
    fn run_tick_group<H: TickHandler>(&mut self, group: TickGroup, dt: f32, paused: bool, handler: &mut H) -> usize {
        let (order, epoch) = self.scheduler.take_group_order(group);
        let mut executed = 0usize;
        for &id in &order {
            let prepared = {
                let objects = &self.objects;
                self.scheduler.prepare_slot_for_tick(id, dt, paused, |target| objects.is_active(target))
            };
            if let Some((tick_id, target, tag, eff_dt)) = prepared {
                handler.on_tick(self, group, tick_id, target, tag, eff_dt);
                executed += 1;
            }
        }
        self.scheduler.restore_group_order(group, order, epoch);
        executed
    }

    fn run_timers<H: TickHandler>(&mut self, dt: f32, frame: u64, handler: &mut H) -> usize {
        if !self.timers.begin_tick(dt, frame) {
            return 0;
        }
        let mut fired = 0usize;
        while let Some((handle, owner, cb)) = {
            let objects = &self.objects;
            self.timers.pop_next_due(|id| objects.is_active(id))
        } {
            handler.on_timer(self, handle, owner, cb);
            {
                let objects = &self.objects;
                self.timers.finish_executing(handle, |id| objects.is_active(id));
            }
            fired += 1;
        }
        self.timers.end_tick(frame);
        fired
    }

    /// Exact structural memory breakdown of this world in bytes.
    pub fn memory_breakdown(&self) -> MemoryBreakdown {
        MemoryBreakdown {
            store: self.objects.memory_usage(),
            names_bytes: self.names.heap_bytes(),
            scheduler_bytes: self.scheduler.heap_bytes(),
            timers_bytes: self.timers.heap_bytes(),
            envelope_bytes: self.envelope.heap_bytes(),
            packages_bytes: self.packages.heap_bytes(),
        }
    }
}
