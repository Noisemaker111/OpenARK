//! On-demand per-actor-class tick census and observable-change profiler (`tick-census.req`).
//! It only measures: every tick it wraps still runs exactly as stock.
// DEAD-END: adaptive.rs distance/motion tick strides skipped behavior (Jon 12/13); -40% GT instructions/tick (0.78 vs 1.30 M, -0.54 ms, Island 30p, 19c1212) but wild AI/move/mesh/buffs ran at 5-15 Hz beyond 150 m.
use crate::stasis::{active_viewer_positions, nearest_viewer_dist_cm};
use ark_contracts::kv::{atomic_write_logged, json_escape};
use ark_contracts::paths::{TICK_CENSUS_JSON, TICK_CENSUS_REQ, TICK_CENSUS_TXT, resolve_state_dir};
use ark_server_abi::offsets::{
    ACTOR_LAST_UNSTASIS_FRAME, ACTOR_NET_DIRTY_BYTE, ACTOR_ROOT_COMPONENT, ACTOR_STASIS_BIT, ACTOR_STASIS_OFF,
    COMP_CACHED_OWNER, COMP_HAS_CACHED_OWNER, GUNSTASIS_FRAME_COUNTER, LEVEL_ACTORS, MOVE_VELOCITY, OBJ_CLASS,
    OBJ_NAME, OBJ_OUTER, SCENE_COMP_CUSTOM_LOC_BYTE, SCENE_COMP_LOC, SCENE_COMP_QUAT, STRUCT_SUPER,
    VSLOT_ACTOR_UNSTASIS, WORLD_PERSISTENT_LEVEL,
};
use ark_server_abi::reflect::{fname_eq_ascii, name as fname_name};
use ark_server_abi::ue::FVector;
use ark_server_abi::watch::DirWatch;
use ark_server_abi::world::actor_root_location;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub static CENSUS_ACTIVE: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn is_active() -> bool {
    CENSUS_ACTIVE.load(Ordering::Relaxed)
}

#[inline]
pub fn rdtsc() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::x86_64::_rdtsc()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Resolves the actor a component belongs to, matching `UActorComponent::GetOwner` (0x2519f00).
#[inline]
pub fn component_owner(has_cached: bool, cached: usize, outer: usize, outer_is_actor: bool) -> Option<usize> {
    use game_toolkit::ptr::{DefaultUserAddr, Validity};
    if has_cached {
        return DefaultUserAddr::is_valid(cached).then_some(cached);
    }
    (DefaultUserAddr::is_valid(outer) && outer_is_actor).then_some(outer)
}

#[derive(Clone, Copy, Default)]
pub struct ObservableSnapshot {
    pub has_loc: bool,
    pub loc: [f32; 3],
    pub quat: [f32; 4],
    pub has_vel: bool,
    pub vel: [f32; 3],
    pub net_dirty: bool,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ObservableDiff {
    pub moved: bool,
    pub rotated: bool,
    pub vel_changed: bool,
    pub net_dirty_after: bool,
    pub any_change: bool,
}

pub fn diff_snapshots(before: &ObservableSnapshot, after: &ObservableSnapshot) -> ObservableDiff {
    let moved = if before.has_loc && after.has_loc {
        let dx = after.loc[0] - before.loc[0];
        let dy = after.loc[1] - before.loc[1];
        let dz = after.loc[2] - before.loc[2];
        (dx * dx + dy * dy + dz * dz) > 1e-4
    } else {
        false
    };
    let rotated = if before.has_loc && after.has_loc {
        let dot = before.quat[0] * after.quat[0]
            + before.quat[1] * after.quat[1]
            + before.quat[2] * after.quat[2]
            + before.quat[3] * after.quat[3];
        (1.0 - dot.abs()) > 1e-6
    } else {
        false
    };
    let vel_changed = if before.has_vel && after.has_vel {
        let dx = after.vel[0] - before.vel[0];
        let dy = after.vel[1] - before.vel[1];
        let dz = after.vel[2] - before.vel[2];
        (dx * dx + dy * dy + dz * dz) > 1e-4
    } else {
        false
    };
    let net_dirty_after = after.net_dirty;
    let net_dirty_newly_set = !before.net_dirty && after.net_dirty;
    let any_change = moved || rotated || vel_changed || net_dirty_newly_set;
    ObservableDiff { moved, rotated, vel_changed, net_dirty_after, any_change }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct BucketKey {
    group: u8,
    kind: &'static str,
    actor_class: String,
    comp_class: String,
}

#[derive(Default)]
struct BucketStats {
    ticks: u64,
    cycles: u64,
    instances: HashSet<usize>,
    moved: u64,
    rotated: u64,
    vel_changed: u64,
    net_dirty_after: u64,
    any_change: u64,
    has_obs: u64,
    dist_lt_50m: u64,
    dist_50_150m: u64,
    dist_gt_150m: u64,
    dist_unknown: u64,
}

pub struct CensusState {
    active: bool,
    wake_mode: bool,
    record: bool,
    wake_warmup: u32,
    wake_actors: Vec<usize>,
    target_frames: u32,
    frames_done: u32,
    start_instant: Instant,
    start_tsc: u64,
    state_dir: Option<PathBuf>,
    watcher: Option<DirWatch>,
    last_poll: Instant,
    class_name_cache: HashMap<usize, String>,
    is_move_comp_cache: HashMap<usize, bool>,
    is_actor_cache: HashMap<usize, bool>,
    buckets: HashMap<BucketKey, BucketStats>,
    total_tick_cycles: u64,
    total_ticks: u64,
}

impl CensusState {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            active: false,
            wake_mode: false,
            record: true,
            wake_warmup: 0,
            wake_actors: Vec::new(),
            target_frames: 0,
            frames_done: 0,
            start_instant: now,
            start_tsc: 0,
            state_dir: None,
            watcher: None,
            last_poll: now,
            class_name_cache: HashMap::with_capacity(512),
            is_move_comp_cache: HashMap::with_capacity(256),
            is_actor_cache: HashMap::with_capacity(256),
            buckets: HashMap::with_capacity(512),
            total_tick_cycles: 0,
            total_ticks: 0,
        }
    }

    fn ensure_state_dir(&mut self) -> Option<PathBuf> {
        if self.state_dir.is_none() {
            self.state_dir = resolve_state_dir();
            if let Some(ref d) = self.state_dir {
                self.watcher = Some(DirWatch::new(d));
            }
        }
        self.state_dir.clone()
    }

    pub fn on_frame_end(&mut self, world: usize) {
        crate::bootprof::runtime_frame_end(world);
        if self.wake_warmup > 0 {
            unsafe { keep_actors_awake(&self.wake_actors) };
            self.wake_warmup -= 1;
            if self.wake_warmup == 0 {
                self.buckets.clear();
                self.total_tick_cycles = 0;
                self.total_ticks = 0;
                self.frames_done = 0;
                self.start_instant = Instant::now();
                self.start_tsc = rdtsc();
                self.active = true;
                CENSUS_ACTIVE.store(self.record, Ordering::Release);
                eprintln!(
                    "arkfix: tick-census active after wake (awake={} actors, record={})",
                    self.wake_actors.len(),
                    self.record
                );
            }
            return;
        }
        if self.active {
            if self.wake_mode {
                unsafe { keep_actors_awake(&self.wake_actors) };
            }
            self.frames_done += 1;
            if self.frames_done >= self.target_frames {
                if self.record {
                    self.finish_and_write();
                } else {
                    self.active = false;
                }
                self.wake_actors.clear();
            }
            return;
        }
        let Some(dir) = self.ensure_state_dir() else { return };
        let now = Instant::now();
        let should_check = if let Some(ref mut w) = self.watcher {
            if w.needs_polling() {
                if now.duration_since(self.last_poll) < Duration::from_millis(500) {
                    false
                } else {
                    self.last_poll = now;
                    true
                }
            } else {
                w.drain_any_throttled(now, Duration::from_millis(100))
            }
        } else {
            false
        };
        if !should_check {
            return;
        }
        crate::bootprof::poll_runtime_request(&dir);
        ark_server_abi::coverage::poll_request(&dir);
        crate::ram::cold::poll_reclaim_request(&dir);
        let req = dir.join(TICK_CENSUS_REQ);
        let Ok(body) = std::fs::read_to_string(&req) else { return };
        let _ = std::fs::remove_file(&req);
        let parts: Vec<&str> = body.split_whitespace().collect();
        let frames: u32 = parts.first().and_then(|s| s.parse().ok()).filter(|&n| n > 0 && n <= 12000).unwrap_or(120);
        let wake = parts.iter().any(|&p| p == "wake");
        self.record = !(wake && parts.iter().any(|&p| p == "hold"));
        self.buckets.clear();
        self.total_tick_cycles = 0;
        self.total_ticks = 0;
        self.target_frames = frames;
        self.frames_done = 0;
        self.wake_mode = wake;
        self.wake_actors.clear();
        if wake {
            self.wake_warmup = 60;
            if world >= 0x10000 {
                self.wake_actors = unsafe { wake_actors_near_viewers(world, 24_000.0) };
            }
            eprintln!("arkfix: tick-census wake warmup started ({frames} frames, awake={} actors)", self.wake_actors.len());
        } else {
            self.start_instant = Instant::now();
            self.start_tsc = rdtsc();
            self.active = true;
            CENSUS_ACTIVE.store(true, Ordering::Release);
            eprintln!("arkfix: tick-census started ({frames} frames)");
        }
    }

    fn class_name(&mut self, obj: usize) -> String {
        if obj < 0x10000 {
            return "<null>".into();
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        if cls < 0x10000 {
            return "<noclass>".into();
        }
        if let Some(s) = self.class_name_cache.get(&cls) {
            return s.clone();
        }
        let name_idx = unsafe { *((cls + OBJ_NAME) as *const i32) };
        let s = fname_name(name_idx).unwrap_or_else(|| format!("cls_{cls:#x}"));
        self.class_name_cache.insert(cls, s.clone());
        s
    }

    fn class_has_super(&mut self, obj: usize, target: &[u8], cache_actor: bool) -> bool {
        if obj < 0x10000 {
            return false;
        }
        let cls = unsafe { *((obj + OBJ_CLASS) as *const usize) };
        if cls < 0x10000 {
            return false;
        }
        let cache = if cache_actor { &mut self.is_actor_cache } else { &mut self.is_move_comp_cache };
        if let Some(&v) = cache.get(&cls) {
            return v;
        }
        let mut cur = cls;
        let mut found = false;
        for _ in 0..32 {
            if cur < 0x10000 {
                break;
            }
            let name_idx = unsafe { *((cur + OBJ_NAME) as *const i32) };
            if fname_eq_ascii(name_idx, target) {
                found = true;
                break;
            }
            cur = unsafe { *((cur + STRUCT_SUPER) as *const usize) };
        }
        cache.insert(cls, found);
        found
    }

    fn is_movement_component(&mut self, obj: usize) -> bool {
        self.class_has_super(obj, b"MovementComponent", false)
    }

    fn is_actor(&mut self, obj: usize) -> bool {
        self.class_has_super(obj, b"Actor", true)
    }

    fn finish_and_write(&mut self) {
        self.active = false;
        CENSUS_ACTIVE.store(false, Ordering::Release);
        let elapsed_s = self.start_instant.elapsed().as_secs_f64().max(1e-6);
        let elapsed_tsc = rdtsc().wrapping_sub(self.start_tsc).max(1);
        let tsc_per_ms = (elapsed_tsc as f64) / (elapsed_s * 1000.0);
        let frames = self.frames_done.max(1) as f64;
        let total_ms_per_tick = (self.total_tick_cycles as f64 / tsc_per_ms) / frames;

        let mut rows: Vec<(&BucketKey, &BucketStats)> = self.buckets.iter().collect();
        rows.sort_by(|a, b| b.1.cycles.cmp(&a.1.cycles));

        let mut txt = String::with_capacity(16384);
        use std::fmt::Write;
        let _ = writeln!(
            txt,
            "Tick census: {} frames in {:.3}s ({:.1} Hz), total tracked ticks={}, tracked_ms/tick={:.3} ms",
            self.frames_done,
            elapsed_s,
            frames / elapsed_s,
            self.total_ticks,
            total_ms_per_tick
        );
        let _ = writeln!(
            txt,
            "{:<5} {:<8} {:<36} {:<30} {:>6} {:>7} {:>8} {:>6} {:>6} {:>6} {:>6} {:>6} {:>15}",
            "grp", "kind", "actor_class", "comp_class", "inst", "t/frm", "ms/tick", "share", "move%", "rot%", "vel%", "chg%", "dist(<50/150/>)"
        );
        let total_cyc = self.total_tick_cycles.max(1) as f64;
        let mut json = String::with_capacity(32768);
        let _ = write!(
            json,
            "{{\"frames\":{},\"elapsed_s\":{:.4},\"hz\":{:.2},\"total_ticks\":{},\"tracked_ms_per_tick\":{:.4},\"buckets\":[",
            self.frames_done,
            elapsed_s,
            frames / elapsed_s,
            self.total_ticks,
            total_ms_per_tick
        );

        for (idx, (k, s)) in rows.iter().enumerate() {
            let ms_tick = (s.cycles as f64 / tsc_per_ms) / frames;
            let share = (s.cycles as f64) * 100.0 / total_cyc;
            let denom = s.has_obs.max(1) as f64;
            let mv_p = s.moved as f64 * 100.0 / denom;
            let rot_p = s.rotated as f64 * 100.0 / denom;
            let vel_p = s.vel_changed as f64 * 100.0 / denom;
            let chg_p = s.any_change as f64 * 100.0 / denom;
            let d_tot = (s.dist_lt_50m + s.dist_50_150m + s.dist_gt_150m).max(1) as f64;
            let d50 = (s.dist_lt_50m as f64 * 100.0 / d_tot) as u32;
            let d150 = (s.dist_50_150m as f64 * 100.0 / d_tot) as u32;
            let dgt = (s.dist_gt_150m as f64 * 100.0 / d_tot) as u32;
            if idx < 60 {
                let _ = writeln!(
                    txt,
                    "{:<5} {:<8} {:<36} {:<30} {:>6} {:>7.1} {:>8.4} {:>5.1}% {:>5.1}% {:>5.1}% {:>5.1}% {:>5.1}% {:>3}/{:>3}/{:>3}",
                    k.group,
                    k.kind,
                    truncate(&k.actor_class, 36),
                    truncate(&k.comp_class, 30),
                    s.instances.len(),
                    s.ticks as f64 / frames,
                    ms_tick,
                    share,
                    mv_p,
                    rot_p,
                    vel_p,
                    chg_p,
                    d50,
                    d150,
                    dgt,
                );
            }
            if idx > 0 {
                json.push(',');
            }
            let _ = write!(
                json,
                "{{\"group\":{},\"kind\":\"{}\",\"actor_class\":\"{}\",\"comp_class\":\"{}\",\"instances\":{},\"ticks\":{},\"ms_per_tick\":{:.5},\"share_pct\":{:.2},\"has_obs\":{},\"moved\":{},\"rotated\":{},\"vel_changed\":{},\"net_dirty\":{},\"any_change\":{},\"dist_lt_50m\":{},\"dist_50_150m\":{},\"dist_gt_150m\":{},\"dist_unknown\":{}}}",
                k.group,
                k.kind,
                json_escape(&k.actor_class),
                json_escape(&k.comp_class),
                s.instances.len(),
                s.ticks,
                ms_tick,
                share,
                s.has_obs,
                s.moved,
                s.rotated,
                s.vel_changed,
                s.net_dirty_after,
                s.any_change,
                s.dist_lt_50m,
                s.dist_50_150m,
                s.dist_gt_150m,
                s.dist_unknown,
            );
        }
        json.push_str("]}\n");

        if let Some(dir) = self.state_dir.as_deref() {
            atomic_write_logged("arkfix", &dir.join(TICK_CENSUS_TXT), &txt);
            atomic_write_logged("arkfix", &dir.join(TICK_CENSUS_JSON), &json);
            eprintln!("arkfix: tick-census wrote {} buckets to {}", rows.len(), dir.display());
        }
    }
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max { s } else { &s[..max] }
}

unsafe fn capture_snapshot(actor: usize, move_comp: usize) -> (ObservableSnapshot, Option<FVector>) {
    let mut snap = ObservableSnapshot::default();
    let mut loc_opt = None;
    if actor >= 0x10000 {
        snap.net_dirty = (unsafe { *((actor + ACTOR_NET_DIRTY_BYTE) as *const u8) } & 1) != 0;
        let root = unsafe { *((actor + ACTOR_ROOT_COMPONENT) as *const usize) };
        if root >= 0x10000 && (unsafe { *((root + SCENE_COMP_CUSTOM_LOC_BYTE) as *const u8) } & 1) == 0 {
            let q = unsafe { *((root + SCENE_COMP_QUAT) as *const [f32; 4]) };
            let l = unsafe { *((root + SCENE_COMP_LOC) as *const [f32; 3]) };
            snap.has_loc = true;
            snap.quat = q;
            snap.loc = l;
            loc_opt = Some(FVector { x: l[0], y: l[1], z: l[2] });
        }
    }
    if move_comp >= 0x10000 {
        snap.has_vel = true;
        snap.vel = unsafe { *((move_comp + MOVE_VELOCITY) as *const [f32; 3]) };
    }
    (snap, loc_opt)
}

pub struct PreparedTick {
    group: u8,
    kind: &'static str,
    tf: usize,
    actor: usize,
    comp: usize,
    move_comp: usize,
    before: ObservableSnapshot,
    loc: Option<FVector>,
    t0: u64,
}

impl CensusState {
    pub unsafe fn before_actor_tick(&mut self, tf: usize, actor: usize, group: u8) -> PreparedTick {
        let (before, loc) = unsafe { capture_snapshot(actor, 0) };
        PreparedTick { group, kind: "Actor", tf, actor, comp: 0, move_comp: 0, before, loc, t0: rdtsc() }
    }

    pub unsafe fn before_comp_tick(&mut self, tf: usize, comp: usize, group: u8) -> PreparedTick {
        let actor = if comp >= 0x10000 {
            let has_cached = (unsafe { *((comp + COMP_HAS_CACHED_OWNER) as *const u8) } & 1) != 0;
            let cached = unsafe { *((comp + COMP_CACHED_OWNER) as *const usize) };
            let outer = unsafe { *((comp + OBJ_OUTER) as *const usize) };
            let outer_is_actor = !has_cached && self.is_actor(outer);
            component_owner(has_cached, cached, outer, outer_is_actor).unwrap_or(0)
        } else {
            0
        };
        let move_comp = if comp >= 0x10000 && self.is_movement_component(comp) { comp } else { 0 };
        let (before, loc) = unsafe { capture_snapshot(actor, move_comp) };
        PreparedTick { group, kind: "Comp", tf, actor, comp, move_comp, before, loc, t0: rdtsc() }
    }

    pub unsafe fn after_tick(&mut self, p: PreparedTick) {
        let dt = rdtsc().wrapping_sub(p.t0);
        let (after, _) = unsafe { capture_snapshot(p.actor, p.move_comp) };
        let diff = diff_snapshots(&p.before, &after);
        let actor_class = if p.actor >= 0x10000 { self.class_name(p.actor) } else { "<none>".into() };
        let comp_class = if p.comp >= 0x10000 { self.class_name(p.comp) } else { "-".into() };

        self.total_tick_cycles += dt;
        self.total_ticks += 1;

        let key = BucketKey { group: p.group, kind: p.kind, actor_class, comp_class };
        let entry = self.buckets.entry(key).or_default();
        entry.ticks += 1;
        entry.cycles += dt;
        entry.instances.insert(p.tf);
        if p.before.has_loc || p.before.has_vel {
            entry.has_obs += 1;
            if diff.moved { entry.moved += 1; }
            if diff.rotated { entry.rotated += 1; }
            if diff.vel_changed { entry.vel_changed += 1; }
            if diff.net_dirty_after { entry.net_dirty_after += 1; }
            if diff.any_change { entry.any_change += 1; }
        }
        if let Some(at) = p.loc {
            match nearest_viewer_dist_cm(at) {
                Some(d) if d < 5_000.0 => entry.dist_lt_50m += 1,
                Some(d) if d < 15_000.0 => entry.dist_50_150m += 1,
                Some(_) => entry.dist_gt_150m += 1,
                None => entry.dist_unknown += 1,
            }
        } else {
            entry.dist_unknown += 1;
        }
    }
}

unsafe fn keep_actors_awake(actors: &[usize]) {
    let g_unstasis = unsafe { *(GUNSTASIS_FRAME_COUNTER as *const i32) };
    for &actor in actors {
        if actor >= 0x10000 && (unsafe { *((actor + 9) as *const u8) } & 0x41) == 0 {
            unsafe { *((actor + ACTOR_LAST_UNSTASIS_FRAME) as *mut i32) = g_unstasis };
        }
    }
}

unsafe fn wake_actors_near_viewers(world: usize, radius_cm: f32) -> Vec<usize> {
    let mut woke = Vec::with_capacity(2048);
    let plevel = unsafe { *((world + WORLD_PERSISTENT_LEVEL) as *const usize) };
    if plevel < 0x10000 {
        return woke;
    }
    let actors_data = unsafe { *((plevel + LEVEL_ACTORS) as *const *const usize) };
    let actors_num = unsafe { *((plevel + LEVEL_ACTORS + 8) as *const i32) };
    if actors_data.is_null() || actors_num <= 0 || actors_num > 500_000 {
        return woke;
    }
    let viewers = active_viewer_positions();
    if viewers.is_empty() {
        return woke;
    }
    let g_unstasis = unsafe { *(GUNSTASIS_FRAME_COUNTER as *const i32) };
    let r2 = radius_cm * radius_cm;
    for i in 0..(actors_num as usize) {
        let actor = unsafe { *actors_data.add(i) };
        if actor < 0x10000 || (unsafe { *((actor + 9) as *const u8) } & 0x41) != 0 {
            continue;
        }
        if let Some(at) = actor_root_location(actor) {
            let near = viewers.iter().any(|v| {
                let dx = at.x - v.x;
                let dy = at.y - v.y;
                dx * dx + dy * dy <= r2
            });
            if near {
                unsafe { *((actor + ACTOR_LAST_UNSTASIS_FRAME) as *mut i32) = g_unstasis };
                let stasised = (unsafe { *((actor + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0;
                if stasised {
                    let vt = unsafe { *(actor as *const *const usize) };
                    if !vt.is_null() {
                        let unstasis: extern "C" fn(usize) = unsafe { std::mem::transmute(*vt.byte_add(VSLOT_ACTOR_UNSTASIS)) };
                        unstasis(actor);
                    }
                }
                woke.push(actor);
            }
        }
    }
    woke
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn component_owner_follows_get_owner_not_raw_outer() {
        assert_eq!(component_owner(true, 0x7000_0000, 0x6000_0000, false), Some(0x7000_0000));
        assert_eq!(component_owner(true, 0, 0x6000_0000, true), None);
        assert_eq!(component_owner(false, 0, 0x6000_0000, true), Some(0x6000_0000));
        assert_eq!(component_owner(false, 0, 0x6000_0000, false), None);
        assert_eq!(component_owner(false, 0, 0, true), None);
    }

    #[test]
    fn diff_detects_no_change_and_quat_sign_flip() {
        let a = ObservableSnapshot {
            has_loc: true,
            loc: [100.0, 200.0, 300.0],
            quat: [0.0, 0.0, 0.0, 1.0],
            has_vel: true,
            vel: [0.0, 0.0, 0.0],
            net_dirty: false,
        };
        let b = ObservableSnapshot { quat: [0.0, 0.0, 0.0, -1.0], ..a };
        let d = diff_snapshots(&a, &b);
        assert!(!d.moved && !d.rotated && !d.vel_changed && !d.any_change);
    }

    #[test]
    fn diff_detects_movement_and_velocity() {
        let a = ObservableSnapshot {
            has_loc: true,
            loc: [0.0, 0.0, 0.0],
            quat: [0.0, 0.0, 0.0, 1.0],
            has_vel: true,
            vel: [0.0, 0.0, 0.0],
            net_dirty: false,
        };
        let b = ObservableSnapshot { loc: [0.5, 0.0, 0.0], vel: [50.0, 0.0, 0.0], ..a };
        let d = diff_snapshots(&a, &b);
        assert!(d.moved && !d.rotated && d.vel_changed && d.any_change);
    }
}
