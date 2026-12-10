//! Opt-in (-arkriskyfixes / -arkslatefix) Slate, stasis, physics AABB, and interface patches.
use super::fname::*;
use super::*;

pub(super) const FF_TABLE_SLOTS: usize = 1 << 17; // 131,072 slots
pub(super) const FF_TABLE_MASK: usize = FF_TABLE_SLOTS - 1;
pub(super) const FF_MAX_PROBE: usize = 32;

#[derive(Clone, Copy)]
pub(super) struct FuncEntry {
    pub(super) class: usize,
    pub(super) class_name: u64,
    pub(super) func_map_num: i32,
    pub(super) include_super: u8,
    pub(super) fname: u64,
    pub(super) func: usize,
}

pub(super) struct FuncDispatchTable {
    pub(super) slots: Box<[AtomicU32]>, // 0 = empty, i+1 = index into arena
    pub(super) arena: Box<[UnsafeCell<FuncEntry>]>,
    pub(super) count: AtomicU32,
    pub(super) insert_lock: Mutex<()>,
}
unsafe impl Sync for FuncDispatchTable {}

pub(super) static FUNC_TABLE: OnceLock<FuncDispatchTable> = OnceLock::new();

impl FuncDispatchTable {
    pub(super) fn new() -> Self {
        let slots: Vec<AtomicU32> = (0..FF_TABLE_SLOTS).map(|_| AtomicU32::new(0)).collect();
        let arena: Vec<_> = (0..FF_ARENA_CAP)
            .map(|_| {
                UnsafeCell::new(FuncEntry { class: 0, class_name: 0, func_map_num: 0, include_super: 0, fname: 0, func: 0 })
            })
            .collect();
        Self {
            slots: slots.into_boxed_slice(),
            arena: arena.into_boxed_slice(),
            count: AtomicU32::new(0),
            insert_lock: Mutex::new(()),
        }
    }

    #[inline]
    pub(super) fn hash(class: usize, fname: u64, include_super: u8) -> usize {
        let mut h = (class as u64).wrapping_mul(0x9e3779b97f4a7c15)
            ^ fname.wrapping_mul(0xbf58476d1ce4e5b9)
            ^ (include_super as u64).wrapping_mul(0x94d049bb133111eb);
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58476d1ce4e5b9);
        h ^= h >> 27;
        h as usize
    }

    #[inline]
    pub(super) fn lookup(&self, class: usize, class_name: u64, func_map_num: i32, fname: u64, include_super: u8) -> Option<usize> {
        let h = Self::hash(class, fname, include_super);
        for step in 0..FF_MAX_PROBE {
            let idx = self.slots[(h + step) & FF_TABLE_MASK].load(Ordering::Acquire);
            if idx == 0 {
                return None;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class
                && e.fname == fname
                && e.include_super == include_super
                && e.class_name == class_name
                && e.func_map_num == func_map_num
            {
                return Some(e.func);
            }
        }
        None
    }

    #[cold]
    pub(super) fn insert(&self, class: usize, class_name: u64, func_map_num: i32, fname: u64, include_super: u8, func: usize) {
        let Ok(_g) = self.insert_lock.try_lock() else { return };
        let h = Self::hash(class, fname, include_super);
        for step in 0..FF_MAX_PROBE {
            let slot = &self.slots[(h + step) & FF_TABLE_MASK];
            let idx = slot.load(Ordering::Relaxed);
            if idx == 0 {
                let n = self.count.load(Ordering::Relaxed) as usize;
                if n >= FF_ARENA_CAP {
                    return;
                }
                unsafe {
                    *self.arena[n].get() = FuncEntry { class, class_name, func_map_num, include_super, fname, func };
                }
                self.count.store((n + 1) as u32, Ordering::Relaxed);
                slot.store((n + 1) as u32, Ordering::Release);
                return;
            }
            let e = unsafe { *self.arena[(idx - 1) as usize].get() };
            if e.class == class && e.fname == fname && e.include_super == include_super {
                if e.class_name == class_name && e.func_map_num == func_map_num {
                    return;
                }
                let n = self.count.load(Ordering::Relaxed) as usize;
                if n >= FF_ARENA_CAP {
                    return;
                }
                unsafe {
                    *self.arena[n].get() = FuncEntry { class, class_name, func_map_num, include_super, fname, func };
                }
                self.count.store((n + 1) as u32, Ordering::Relaxed);
                slot.store((n + 1) as u32, Ordering::Release);
                return;
            }
        }
    }
}

pub(super) unsafe extern "system" fn find_function_by_name(class: usize, fname: u64, include_super: i32) -> usize {
    let orig: unsafe extern "system" fn(usize, u64, i32) -> usize =
        unsafe { core::mem::transmute(FIND_FUNC_ORIG.load(Ordering::Acquire)) };
    if class == 0 || gframe_counter() < 10 {
        count(C_FIND_FUNC, true);
        return unsafe { orig(class, fname, include_super) };
    }
    let inc = u8::from(include_super != 0);
    let class_name = unsafe { *((class + 0x18) as *const u64) };
    let func_map_num = unsafe { *((class + 0x110) as *const i32) };
    let tbl = FUNC_TABLE.get_or_init(FuncDispatchTable::new);
    if let Some(f) = tbl.lookup(class, class_name, func_map_num, fname, inc) {
        count(C_FIND_FUNC, false);
        return f;
    }
    count(C_FIND_FUNC, true);
    let res = unsafe { orig(class, fname, include_super) };
    // Cache both hits and negative (null) lookups, keyed by include_super.
    tbl.insert(class, class_name, func_map_num, fname, inc, res);
    res
}

// ---------------------------------------------------------------------------
// 3. Movement-gated AShooterPlayerController::TickStasisForCharacter (/Od)
// Compiled unoptimized (/Od, 12.8 KB) in ShooterGame.exe and runs a full-world
// octree sphere overlap every frame in single-player/listen-server. Skips redundant
// queries when the player moved <250 cm within 0.25 s (stasis timeout is seconds).
// ---------------------------------------------------------------------------
pub(super) static TICK_STASIS_ORIG: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct FVector {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) z: f32,
}

#[derive(Clone, Copy)]
pub(super) struct StasisEntry {
    pub(super) character: usize,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) z: f32,
    pub(super) last_time: f64,
    pub(super) valid: bool,
}

pub(super) struct StasisCache {
    pub(super) world: usize,
    pub(super) entries: [StasisEntry; 64],
    pub(super) next_evict: usize,
}

impl StasisCache {
    const fn new() -> Self {
        Self {
            world: 0,
            entries: [StasisEntry { character: 0, x: 0.0, y: 0.0, z: 0.0, last_time: 0.0, valid: false }; 64],
            next_evict: 0,
        }
    }

    pub(super) fn should_skip(&mut self, world: usize, character: usize, loc: FVector, world_time: f64) -> bool {
        const MAX_DIST_SQ: f32 = 250.0 * 250.0;
        const REFRESH_SECS: f64 = 0.25;
        if self.world != world {
            self.world = world;
            for e in &mut self.entries {
                e.valid = false;
            }
            self.next_evict = 0;
        }
        let mut match_idx: Option<usize> = None;
        let mut free_idx: Option<usize> = None;
        for (i, e) in self.entries.iter().enumerate() {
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
            let e = &mut self.entries[i];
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
            let s = self.next_evict;
            self.next_evict = (s + 1) & 63;
            s
        });
        self.entries[slot] = StasisEntry { character, x: loc.x, y: loc.y, z: loc.z, last_time: world_time, valid: true };
        false
    }
}

thread_local! {
    static STASIS_CACHE: std::cell::RefCell<StasisCache> = const { std::cell::RefCell::new(StasisCache::new()) };
}

// Win64 ABI passes 12-byte `FVector` by hidden pointer in R8 (`at_ptr`).
pub(super) unsafe extern "system" fn tick_stasis_for_character(world: usize, character: usize, at_ptr: *const FVector) {
    let orig: unsafe extern "system" fn(usize, usize, *const FVector) =
        unsafe { core::mem::transmute(TICK_STASIS_ORIG.load(Ordering::Relaxed)) };
    if world == 0 || at_ptr.is_null() {
        unsafe { orig(world, character, at_ptr) };
        return;
    }
    // Offsets verified from ShooterGame.pdb + disassembly of 0112afa0:
    // UWorld::TimeSeconds = +0xaf0, AActor::RootComponent = +0x250,
    // USceneComponent custom-location flag bit 0 = +0x110, ComponentToWorld.Translation = +0x0f0.
    let world_time = unsafe { *((world + 0xaf0) as *const f64) };
    let loc = if character == 0 {
        unsafe { *at_ptr }
    } else {
        let root = unsafe { *((character + 0x250) as *const usize) };
        if root == 0 || (unsafe { *((root + 0x110) as *const u32) } & 1) != 0 {
            unsafe { orig(world, character, at_ptr) };
            return;
        }
        unsafe { *((root + 0x0f0) as *const FVector) }
    };
    let skip = STASIS_CACHE.with(|c| c.borrow_mut().should_skip(world, character, loc, world_time));
    count(C_STASIS, !skip);
    if !skip {
        unsafe { orig(world, character, at_ptr) };
    }
}

// ---------------------------------------------------------------------------
// 4. Pause SetTimerForNextTick Blueprint busy-loops on stasised actors
// AActor::Stasis only clears looping timers, so non-looping SetTimerForNextTick chains on
// stasised creatures keep running the Blueprint VM every frame forever in single-player/host.
// Park dynamic next-tick timers on stasised AActors (+0x90 bit 0x40) and resume on unstasis.
// ---------------------------------------------------------------------------
pub(super) const ACTOR_STASIS_OFF: usize = 0x90;
pub(super) const ACTOR_STASIS_BIT: u8 = 0x40;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct WeakObjectPtr {
    pub(super) object_index: i32,
    pub(super) serial_number: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct TimerUnifiedDelegate {
    pub(super) func_delegate: usize, // +0x00 (null for dynamic BP delegates)
    pub(super) weak: WeakObjectPtr,  // +0x08
    pub(super) func_name: u64,       // +0x10
    pub(super) quick_cache: usize,   // +0x18
}

pub(super) struct ParkedNextTick {
    pub(super) mgr: usize,
    pub(super) del: TimerUnifiedDelegate,
    pub(super) allow_dup: u8,
}

pub(super) struct StasisTimerState {
    pub(super) parked: Vec<ParkedNextTick>,
    pub(super) is_actor_cache: std::collections::HashMap<usize, (i32, bool)>,
}

impl StasisTimerState {
    pub(super) fn new() -> Self {
        Self { parked: Vec::with_capacity(256), is_actor_cache: std::collections::HashMap::with_capacity(512) }
    }

    pub(super) fn is_actor(&mut self, obj: usize) -> bool {
        if obj == 0 {
            return false;
        }
        let cls = unsafe { *((obj + 0x10) as *const usize) };
        if cls == 0 {
            return false;
        }
        let cls_name = unsafe { *((cls + 0x18) as *const i32) };
        if let Some(&(cached_name, res)) = self.is_actor_cache.get(&cls) {
            if cached_name == cls_name {
                return res;
            }
        }
        let mut cur = cls;
        let mut found = false;
        for _ in 0..32 {
            if cur == 0 {
                break;
            }
            let name_idx = unsafe { *((cur + 0x18) as *const i32) };
            if fname_eq_ascii(name_idx, b"Actor") {
                found = true;
                break;
            }
            cur = unsafe { *((cur + 0x30) as *const usize) }; // UStruct::SuperStruct
        }
        self.is_actor_cache.insert(cls, (cls_name, found));
        found
    }
}

pub(super) fn fname_eq_ascii(name_idx: i32, target: &[u8]) -> bool {
    if name_idx < 0 {
        return false;
    }
    let Some(names) = OpenPtrIndex::names_array() else { return false };
    let ci = (name_idx as usize) >> 14;
    let ei = (name_idx as usize) & 0x3fff;
    if ci >= 256 {
        return false;
    }
    let chunk = names.chunks[ci];
    if chunk.is_null() {
        return false;
    }
    let entry = unsafe { *chunk.add(ei) };
    if entry.is_null() {
        return false;
    }
    let is_wide = unsafe { ((*entry).index & 1) != 0 };
    if is_wide {
        let p = unsafe { (*entry).wide_ptr() };
        for (i, &b) in target.iter().enumerate() {
            if unsafe { *p.add(i) } != b as u16 {
                return false;
            }
        }
        unsafe { *p.add(target.len()) == 0 }
    } else {
        let p = unsafe { (*entry).ansi_ptr() };
        for (i, &b) in target.iter().enumerate() {
            if unsafe { *p.add(i) } != b {
                return false;
            }
        }
        unsafe { *p.add(target.len()) == 0 }
    }
}

pub(super) static WEAK_PTR_GET_ADDR: AtomicUsize = AtomicUsize::new(0);
pub(super) static SET_NEXT_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static TIMER_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static PARKED_TIMER_COUNT: AtomicUsize = AtomicUsize::new(0);
pub(super) static STASIS_TIMERS: OnceLock<Mutex<StasisTimerState>> = OnceLock::new();

#[inline]
pub(super) unsafe fn weak_ptr_get(weak: *const WeakObjectPtr) -> usize {
    let addr = WEAK_PTR_GET_ADDR.load(Ordering::Relaxed);
    if addr == 0 {
        return 0;
    }
    let f: unsafe extern "system" fn(*const WeakObjectPtr) -> usize = unsafe { core::mem::transmute(addr) };
    unsafe { f(weak) }
}

#[inline]
pub(super) unsafe fn actor_is_stasised(actor: usize) -> bool {
    (unsafe { *((actor + ACTOR_STASIS_OFF) as *const u8) } & ACTOR_STASIS_BIT) != 0
}

pub(super) unsafe extern "system" fn set_timer_for_next_tick(mgr: usize, del: *const TimerUnifiedDelegate, allow_dup: u8) {
    let orig: unsafe extern "system" fn(usize, *const TimerUnifiedDelegate, u8) =
        unsafe { core::mem::transmute(SET_NEXT_TICK_ORIG.load(Ordering::Relaxed)) };
    if !del.is_null() && unsafe { (*del).func_delegate } == 0 {
        let obj = unsafe { weak_ptr_get(&(*del).weak) };
        if obj != 0 && unsafe { actor_is_stasised(obj) } {
            let state = STASIS_TIMERS.get_or_init(|| Mutex::new(StasisTimerState::new()));
            let mut st = state.lock().unwrap();
            if st.is_actor(obj) {
                let d = unsafe { *del };
                let dup = allow_dup == 0
                    && st.parked.iter().any(|p| {
                        p.mgr == mgr
                            && p.del.weak.object_index == d.weak.object_index
                            && p.del.weak.serial_number == d.weak.serial_number
                            && p.del.func_name == d.func_name
                    });
                if !dup {
                    st.parked.push(ParkedNextTick { mgr, del: d, allow_dup });
                    PARKED_TIMER_COUNT.store(st.parked.len(), Ordering::Relaxed);
                }
                return;
            }
        }
    }
    unsafe { orig(mgr, del, allow_dup) };
}

pub(super) unsafe extern "system" fn timer_manager_tick(mgr: usize, delta: f32) {
    let orig: unsafe extern "system" fn(usize, f32) =
        unsafe { core::mem::transmute(TIMER_TICK_ORIG.load(Ordering::Relaxed)) };
    if PARKED_TIMER_COUNT.load(Ordering::Relaxed) != 0 {
        if let Some(state) = STASIS_TIMERS.get() {
            let mut to_resume: Vec<ParkedNextTick> = Vec::new();
            {
                let mut st = state.lock().unwrap();
                let mut i = 0;
                while i < st.parked.len() {
                    if st.parked[i].mgr != mgr {
                        i += 1;
                        continue;
                    }
                    let obj = unsafe { weak_ptr_get(&st.parked[i].del.weak) };
                    if obj == 0 {
                        st.parked.swap_remove(i);
                    } else if !unsafe { actor_is_stasised(obj) } {
                        to_resume.push(st.parked.swap_remove(i));
                    } else {
                        i += 1;
                    }
                }
                PARKED_TIMER_COUNT.store(st.parked.len(), Ordering::Relaxed);
            }
            if !to_resume.is_empty() {
                let orig_set: unsafe extern "system" fn(usize, *const TimerUnifiedDelegate, u8) =
                    unsafe { core::mem::transmute(SET_NEXT_TICK_ORIG.load(Ordering::Relaxed)) };
                for p in to_resume {
                    unsafe { orig_set(p.mgr, &p.del, p.allow_dup) };
                }
            }
        }
    }
    super::observe_timer_tick(delta);
    unsafe { orig(mgr, delta) };
}

// ---------------------------------------------------------------------------
// 5. Fast row-major Fog-of-War `UpdateBuffer` (replaces `/Od` column-major loop)
// Stock `UpdateBuffer` (0023d900) burns 1.9–2.5% of the entire game thread every

// for companion POI markers even when stationary. Re-queries immediately on >250 cm move
// or every 2.0 s while stationary.
// ---------------------------------------------------------------------------
pub(super) static TICK_POI_ORIG: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
pub(super) struct MoveGate {
    pub(super) key: usize,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) z: f32,
    pub(super) last_ns: u64,
    pub(super) valid: bool,
}

impl MoveGate {
    const fn new() -> Self {
        Self { key: 0, x: 0.0, y: 0.0, z: 0.0, last_ns: 0, valid: false }
    }

    #[inline]
    pub(super) fn should_skip(&mut self, key: usize, loc: FVector, now_ns: u64, refresh_ns: u64, max_dist_sq: f32) -> bool {
        if self.valid && self.key == key {
            let (dx, dy, dz) = (loc.x - self.x, loc.y - self.y, loc.z - self.z);
            let dt = now_ns.saturating_sub(self.last_ns);
            if dt < refresh_ns && (dx * dx + dy * dy + dz * dz) < max_dist_sq {
                return true;
            }
        }
        self.key = key;
        self.x = loc.x;
        self.y = loc.y;
        self.z = loc.z;
        self.last_ns = now_ns;
        self.valid = true;
        false
    }
}

#[inline]
pub(super) fn mono_ns() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
}

#[inline]
pub(super) unsafe fn actor_location(actor: usize) -> Option<FVector> {
    if actor == 0 {
        return None;
    }
    let root = unsafe { *((actor + 0x250) as *const usize) };
    if root == 0 || (unsafe { *((root + 0x110) as *const u32) } & 1) != 0 {
        return None;
    }
    Some(unsafe { *((root + 0x0f0) as *const FVector) })
}

thread_local! {
    static POI_GATE: std::cell::RefCell<MoveGate> = const { std::cell::RefCell::new(MoveGate::new()) };
    static PAINT_GATE: std::cell::RefCell<MoveGate> = const { std::cell::RefCell::new(MoveGate::new()) };
}

pub(super) unsafe extern "system" fn tick_search_for_pois(pc: usize, dt: f32) {
    let orig: unsafe extern "system" fn(usize, f32) =
        unsafe { core::mem::transmute(TICK_POI_ORIG.load(Ordering::Relaxed)) };
    if pc != 0 {
        let pawn = unsafe { *((pc + 0x498) as *const usize) };
        if let Some(loc) = unsafe { actor_location(pawn) } {
            let now = mono_ns();
            let skip = POI_GATE.with(|g| g.borrow_mut().should_skip(pc, loc, now, 2_000_000_000, 250.0 * 250.0));
            count(C_POI, !skip);
            if skip {
                return;
            }
            unsafe { orig(pc, dt) };
            return;
        }
    }
    count(C_POI, true);
    unsafe { orig(pc, dt) };
}

// ---------------------------------------------------------------------------
// 7. Movement/idle-gated `UPaintingStreamingComponent::TickComponent` (2.0% GT / 5.5% octree)
// Scans the full world primitive octree every frame for painted structures even when zero
// streaming jobs are pending and the player is stationary. Always runs immediately when any
// job is pending (`ServerPendingJobs` +0x130 or `ClientPendingJobs` +0x140), on >250 cm move,
// or at 4 Hz (0.25 s) stationary.
// ---------------------------------------------------------------------------
pub(super) static PAINTING_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

pub(super) unsafe extern "system" fn painting_streaming_tick(comp: usize, dt: f32, tick_type: i32, tf: usize) {
    let orig: unsafe extern "system" fn(usize, f32, i32, usize) =
        unsafe { core::mem::transmute(PAINTING_TICK_ORIG.load(Ordering::Relaxed)) };
    if comp != 0 {
        let server_jobs = unsafe { *((comp + 0x130) as *const i32) };
        let client_jobs = unsafe { *((comp + 0x140) as *const i32) };
        if server_jobs <= 0 && client_jobs <= 0 {
            let owner = unsafe { *((comp + 0xc0) as *const usize) };
            let loc = unsafe { actor_location(owner) }.unwrap_or(FVector { x: 0.0, y: 0.0, z: 0.0 });
            let now = mono_ns();
            let skip = PAINT_GATE.with(|g| g.borrow_mut().should_skip(comp, loc, now, 250_000_000, 250.0 * 250.0));
            count(C_PAINTING, !skip);
            if skip {
                return;
            }
            unsafe { orig(comp, dt, tick_type, tf) };
            return;
        }
    }
    count(C_PAINTING, true);
    unsafe { orig(comp, dt, tick_type, tf) };
}

// ---------------------------------------------------------------------------
// 8. Lazy on-demand `UPrimalUI::PopulateWidgetGeometryCache` (3.0–4.4% GT -> 0.0%)
// Stock `UPrimalUI::Tick_Implementation` empties `CachedWidgetGeometry` (+0x4B0) and
// walks all ~300 Slate widgets every single frame, even on keyboard+mouse where
// `CachedWidgetGeometry` is never queried.
// On top-level calls when `!bCachedIsGamepadActive` (+0x478 == 0):
// - Save the root `FGeometry` (52 B) for `ui` and skip the recursive tree walk.
// - In `UPrimalUI::GetWidgetGeometry` (`00c5f5e0`), if `CachedWidgetGeometry` is empty
//   (`arr_num <= free_num`), lazily populate it on demand from the saved root `FGeometry`
//   and `UWidget::GetCachedWidget(ui)` so any caller still gets the exact geometry.
// ---------------------------------------------------------------------------
pub(super) static POPULATE_GEOM_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static GET_WIDGET_GEOM_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static GET_CACHED_WIDGET_ADDR: AtomicUsize = AtomicUsize::new(0);
pub(super) static SHARED_SWIDGET_DTOR_ADDR: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
pub(super) struct TSharedPtrRaw {
    pub(super) ptr: *mut c_void,
    pub(super) ref_ctrl: *mut c_void,
}

#[repr(C)]
pub(super) struct FArrangedWidgetRaw {
    pub(super) geom: [u8; 52],
    pub(super) _pad: [u8; 4],
    pub(super) widget: TSharedPtrRaw,
}

#[derive(Clone, Copy)]
pub(super) struct UiGeomEntry {
    pub(super) ui: usize,
    pub(super) geom: [u8; 52],
    pub(super) last_ns: u64,
    pub(super) valid: bool,
}

pub(super) struct UiGeomCache {
    pub(super) entries: [UiGeomEntry; 32],
    pub(super) next_evict: usize,
}

impl UiGeomCache {
    const fn new() -> Self {
        Self {
            entries: [UiGeomEntry { ui: 0, geom: [0; 52], last_ns: 0, valid: false }; 32],
            next_evict: 0,
        }
    }

    pub(super) fn save(&mut self, ui: usize, geom: [u8; 52], now_ns: u64) {
        let mut free_idx = None;
        for (i, e) in self.entries.iter_mut().enumerate() {
            if !e.valid {
                if free_idx.is_none() {
                    free_idx = Some(i);
                }
                continue;
            }
            if e.ui == ui {
                e.geom = geom;
                e.last_ns = now_ns;
                return;
            }
        }
        let slot = free_idx.unwrap_or_else(|| {
            let s = self.next_evict;
            self.next_evict = (s + 1) & 31;
            s
        });
        self.entries[slot] = UiGeomEntry { ui, geom, last_ns: now_ns, valid: true };
    }

    pub(super) fn get(&self, ui: usize) -> Option<[u8; 52]> {
        for e in &self.entries {
            if e.valid && e.ui == ui {
                return Some(e.geom);
            }
        }
        None
    }
}

thread_local! {
    static POPULATE_GEOM_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static UI_GEOM_CACHE: std::cell::RefCell<UiGeomCache> = const { std::cell::RefCell::new(UiGeomCache::new()) };
}

pub(super) unsafe extern "system" fn populate_widget_geom(ui: usize, arranged: *mut c_void) {
    let orig: unsafe extern "system" fn(usize, *mut c_void) =
        unsafe { core::mem::transmute(POPULATE_GEOM_ORIG.load(Ordering::Relaxed)) };
    let depth = POPULATE_GEOM_DEPTH.with(|d| {
        let cur = d.get();
        d.set(cur + 1);
        cur
    });
    if depth == 0 && ui != 0 && !arranged.is_null() {
        let vis = unsafe { *((ui + 0xd0) as *const u8) };
        if vis == 1 || vis == 2 {
            count(C_UI_GEOM, false);
            POPULATE_GEOM_DEPTH.with(|d| d.set(0));
            return;
        }
        let gamepad = unsafe { *((ui + 0x478) as *const u8) };
        let force_dirty = unsafe { *((ui + 0x48d) as *const u8) };
        if gamepad == 0 && force_dirty == 0 && GET_WIDGET_GEOM_ORIG.load(Ordering::Relaxed) != 0 {
            let geom = unsafe { *(arranged as *const [u8; 52]) };
            UI_GEOM_CACHE.with(|c| c.borrow_mut().save(ui, geom, mono_ns()));
            count(C_UI_GEOM, false);
            POPULATE_GEOM_DEPTH.with(|d| d.set(0));
            return;
        }
        count(C_UI_GEOM, true);
    }
    unsafe { orig(ui, arranged) };
    POPULATE_GEOM_DEPTH.with(|d| d.set(depth));
}

pub(super) unsafe extern "system" fn get_widget_geom_lazy(ui: usize, widget: *mut c_void, out_geom: *mut c_void) -> u8 {
    let orig: unsafe extern "system" fn(usize, *mut c_void, *mut c_void) -> u8 =
        unsafe { core::mem::transmute(GET_WIDGET_GEOM_ORIG.load(Ordering::Relaxed)) };
    if ui != 0 && !widget.is_null() {
        let arr_num = unsafe { *((ui + 0x4b8) as *const i32) };
        let free_num = unsafe { *((ui + 0x4e4) as *const i32) };
        if arr_num <= free_num {
            if let Some(root_geom) = UI_GEOM_CACHE.with(|c| c.borrow().get(ui)) {
                let get_cw = GET_CACHED_WIDGET_ADDR.load(Ordering::Relaxed);
                let dtor_addr = SHARED_SWIDGET_DTOR_ADDR.load(Ordering::Relaxed);
                let pop_orig = POPULATE_GEOM_ORIG.load(Ordering::Relaxed);
                if get_cw != 0 && dtor_addr != 0 && pop_orig != 0 {
                    let f_get_cw: unsafe extern "system" fn(usize, *mut TSharedPtrRaw) -> *mut TSharedPtrRaw =
                        unsafe { core::mem::transmute(get_cw) };
                    let f_dtor: unsafe extern "system" fn(*mut TSharedPtrRaw) =
                        unsafe { core::mem::transmute(dtor_addr) };
                    let f_pop: unsafe extern "system" fn(usize, *mut c_void) =
                        unsafe { core::mem::transmute(pop_orig) };
                    let mut sp = TSharedPtrRaw { ptr: core::ptr::null_mut(), ref_ctrl: core::ptr::null_mut() };
                    unsafe { f_get_cw(ui, &mut sp) };
                    if !sp.ptr.is_null() {
                        let mut arranged = FArrangedWidgetRaw { geom: root_geom, _pad: [0; 4], widget: sp };
                        POPULATE_GEOM_DEPTH.with(|d| d.set(1));
                        unsafe { f_pop(ui, &mut arranged as *mut FArrangedWidgetRaw as *mut c_void) };
                        POPULATE_GEOM_DEPTH.with(|d| d.set(0));
                        unsafe { f_dtor(&mut arranged.widget) };
                    } else if !sp.ref_ctrl.is_null() {
                        unsafe { f_dtor(&mut sp) };
                    }
                }
            }
        }
    }
    unsafe { orig(ui, widget, out_geom) }
}

// ---------------------------------------------------------------------------
// 10. Movement/2s gate on `APrimalCharacter::TagFriendlyStructures` (9.5% GT in base-3000)
// Runs a 480 m × 480 m × 480 m octree overlap (`24,000` UU half-extent) every single tick
// just to refresh multi-day structure auto-decay timestamps. Re-runs immediately on >10 m
// move or every 2.0 s while stationary.
// ---------------------------------------------------------------------------
pub(super) static TAG_FRIENDLY_ORIG: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TAG_FRIENDLY_GATE: std::cell::RefCell<MoveGate> = const { std::cell::RefCell::new(MoveGate::new()) };
}

pub(super) unsafe extern "system" fn tag_friendly_structures(character: usize) {
    let orig: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(TAG_FRIENDLY_ORIG.load(Ordering::Relaxed)) };
    if character != 0 {
        if let Some(loc) = unsafe { actor_location(character) } {
            let now = mono_ns();
            let skip = TAG_FRIENDLY_GATE.with(|g| g.borrow_mut().should_skip(character, loc, now, 2_000_000_000, 1000.0 * 1000.0));
            count(C_TAG_FRIENDLY, !skip);
            if skip {
                return;
            }
            unsafe { orig(character) };
            return;
        }
    }
    count(C_TAG_FRIENDLY, true);
    unsafe { orig(character) };
}

// ---------------------------------------------------------------------------
// 11. Spatial/time cache on `ABiomeZoneVolume::IsPointInVacuumBase` (1.3% GT in base-3000)
// Called every tick by `ADayCycleAmbientSound::UpdateDayCycleSounds` to test if the camera
// is inside an underwater Tek vacuum compartment (300 UU PhysX sphere overlap against all
// nearby base structures). Caches for 100 ms while point stays within 50 cm.
// ---------------------------------------------------------------------------
pub(super) static VACUUM_BASE_ORIG: AtomicUsize = AtomicUsize::new(0);

pub(super) struct VacuumCache {
    pub(super) gate: MoveGate,
    pub(super) result: u8,
}

thread_local! {
    static VACUUM_CACHE: std::cell::RefCell<VacuumCache> = const {
        std::cell::RefCell::new(VacuumCache { gate: MoveGate::new(), result: 0 })
    };
}

pub(super) unsafe extern "system" fn is_point_in_vacuum_base(world: usize, loc: *const FVector) -> u8 {
    let orig: unsafe extern "system" fn(usize, *const FVector) -> u8 =
        unsafe { core::mem::transmute(VACUUM_BASE_ORIG.load(Ordering::Relaxed)) };
    if world != 0 && !loc.is_null() {
        let pos = unsafe { *loc };
        let now = mono_ns();
        let hit = VACUUM_CACHE.with(|c| {
            let mut c = c.borrow_mut();
            if c.gate.should_skip(world, pos, now, 100_000_000, 50.0 * 50.0) {
                Some(c.result)
            } else {
                None
            }
        });
        if let Some(res) = hit {
            count(C_VACUUM_BASE, false);
            return res;
        }
        count(C_VACUUM_BASE, true);
        let res = unsafe { orig(world, loc) };
        VACUUM_CACHE.with(|c| c.borrow_mut().result = res);
        return res;
    }
    count(C_VACUUM_BASE, true);
    unsafe { orig(world, loc) }
}

// ---------------------------------------------------------------------------
// 12. HUD-scoped 100 ms / 50 cm cache on `AShooterHUD::DrawUIHUD` -> `OverlappingActors`
// `AShooterHUD::DrawUIHUD` burns 5.5% of the entire game thread in `base-3000` running a
// PhysX `GeomOverlapMulti_PhysX` sphere query over every base structure at 150+ FPS just
// to draw floating HUD labels. Because `FOverlapResult` (24 B) holds `TWeakObjectPtr`s,
// reusing the query result for 100 ms within 50 cm ONLY while inside `DrawUIHUD` is 100%
// GC/destruction-safe and never affects gameplay or AI callers.
// ---------------------------------------------------------------------------
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct OverlapResult {
    pub(super) bytes: [u8; 24],
}

#[repr(C)]
pub(super) struct TArrayOverlap {
    pub(super) data: *mut OverlapResult,
    pub(super) num: i32,
    pub(super) max: i32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct HudOverlapKey {
    pub(super) world: usize,
    pub(super) radius_bits: u32,
    pub(super) channel: i32,
    pub(super) ignore: usize,
    pub(super) trace_tag: u64,
    pub(super) trace_complex: u8,
}

pub(super) struct HudOverlapEntry {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) z: f32,
    pub(super) last_ns: u64,
    pub(super) ret: u8,
    pub(super) results: Vec<OverlapResult>,
}

pub(super) static DRAW_UI_HUD_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static OVERLAPPING_ACTORS_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static FMEM_MALLOC_ADDR: AtomicUsize = AtomicUsize::new(0);
pub(super) static FMEM_FREE_ADDR: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static IN_DRAW_UI_HUD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static HUD_OVERLAP_CACHE: std::cell::RefCell<std::collections::HashMap<HudOverlapKey, HudOverlapEntry>> =
        std::cell::RefCell::new(std::collections::HashMap::with_capacity(64));
}

pub(super) unsafe extern "system" fn draw_ui_hud(hud: usize, canvas: usize) {
    let orig: unsafe extern "system" fn(usize, usize) =
        unsafe { core::mem::transmute(DRAW_UI_HUD_ORIG.load(Ordering::Relaxed)) };
    IN_DRAW_UI_HUD.with(|d| d.set(d.get() + 1));
    unsafe { orig(hud, canvas) };
    IN_DRAW_UI_HUD.with(|d| d.set(d.get().saturating_sub(1)));
}

pub(super) unsafe fn write_overlap_array(out: *mut TArrayOverlap, items: &[OverlapResult]) -> bool {
    let n = items.len();
    if n == 0 {
        unsafe { (*out).num = 0 };
        return true;
    }
    let cur_max = unsafe { (*out).max } as usize;
    if n > cur_max {
        let malloc_addr = FMEM_MALLOC_ADDR.load(Ordering::Relaxed);
        let free_addr = FMEM_FREE_ADDR.load(Ordering::Relaxed);
        if malloc_addr == 0 || free_addr == 0 {
            return false;
        }
        let f_malloc: unsafe extern "system" fn(usize, u32) -> *mut c_void = unsafe { core::mem::transmute(malloc_addr) };
        let f_free: unsafe extern "system" fn(*mut c_void) = unsafe { core::mem::transmute(free_addr) };
        let new_buf = unsafe { f_malloc(n * core::mem::size_of::<OverlapResult>(), 8) } as *mut OverlapResult;
        if new_buf.is_null() {
            return false;
        }
        let old_buf = unsafe { (*out).data };
        if !old_buf.is_null() {
            unsafe { f_free(old_buf as *mut c_void) };
        }
        unsafe {
            (*out).data = new_buf;
            (*out).max = n as i32;
        }
    }
    unsafe {
        core::ptr::copy_nonoverlapping(items.as_ptr(), (*out).data, n);
        (*out).num = n as i32;
    }
    true
}

pub(super) unsafe extern "system" fn overlapping_actors_hook(
    world: usize,
    out: *mut TArrayOverlap,
    origin: *const FVector,
    radius: f32,
    channel: i32,
    ignore: usize,
    trace_tag: u64,
    trace_complex: u8,
) -> u8 {
    let orig: unsafe extern "system" fn(usize, *mut TArrayOverlap, *const FVector, f32, i32, usize, u64, u8) -> u8 =
        unsafe { core::mem::transmute(OVERLAPPING_ACTORS_ORIG.load(Ordering::Relaxed)) };
    let in_hud = IN_DRAW_UI_HUD.with(|d| d.get()) > 0;
    if !in_hud || world == 0 || out.is_null() || origin.is_null() {
        return unsafe { orig(world, out, origin, radius, channel, ignore, trace_tag, trace_complex) };
    }

    let pos = unsafe { *origin };
    let key = HudOverlapKey {
        world,
        radius_bits: radius.to_bits(),
        channel,
        ignore,
        trace_tag,
        trace_complex,
    };
    let now = mono_ns();
    const REFRESH_NS: u64 = 250_000_000; // 4 Hz stationary refresh for floating HUD labels / mate boost
    const MAX_DIST_SQ: f32 = 50.0 * 50.0;

    let hit = HUD_OVERLAP_CACHE.with(|cache| {
        let cache = cache.borrow();
        if let Some(e) = cache.get(&key) {
            if now.saturating_sub(e.last_ns) < REFRESH_NS {
                let (dx, dy, dz) = (pos.x - e.x, pos.y - e.y, pos.z - e.z);
                if dx * dx + dy * dy + dz * dz < MAX_DIST_SQ {
                    if unsafe { write_overlap_array(out, &e.results) } {
                        return Some(e.ret);
                    }
                }
            }
        }
        None
    });
    if let Some(ret) = hit {
        count(C_HUD_OVERLAP, false);
        return ret;
    }

    count(C_HUD_OVERLAP, true);
    let ret = unsafe { orig(world, out, origin, radius, channel, ignore, trace_tag, trace_complex) };
    let num = unsafe { (*out).num };
    let data = unsafe { (*out).data };
    let slice = if num > 0 && !data.is_null() {
        unsafe { core::slice::from_raw_parts(data, num as usize) }
    } else {
        &[]
    };
    HUD_OVERLAP_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(e) = cache.get_mut(&key) {
            e.x = pos.x;
            e.y = pos.y;
            e.z = pos.z;
            e.last_ns = now;
            e.ret = ret;
            e.results.clear();
            e.results.extend_from_slice(slice);
        } else {
            if cache.len() >= 512 {
                cache.clear();
            }
            cache.insert(
                key,
                HudOverlapEntry {
                    x: pos.x,
                    y: pos.y,
                    z: pos.z,
                    last_ns: now,
                    ret,
                    results: slice.to_vec(),
                },
            );
        }
    });
    ret
}

// ---------------------------------------------------------------------------
// 13. 50 Hz idle gate on `FVoiceEngineSteam::Tick` (1.2% GT self time)
// Calls `ISteamUser::GetAvailableVoice()` IPC into steamclient64.dll on every single
// 150–200 FPS frame even though Steam voice frames are 20 ms (50 Hz). When the previous
// poll reported no data (`AvailableVoiceResult` at `+0x28 != 0`), throttle to 20 ms.
// ---------------------------------------------------------------------------
pub(super) static VOICE_STEAM_TICK_ORIG: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static VOICE_LAST_NS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub(super) unsafe extern "system" fn voice_steam_tick(this: usize, dt: f32) {
    let orig: unsafe extern "system" fn(usize, f32) =
        unsafe { core::mem::transmute(VOICE_STEAM_TICK_ORIG.load(Ordering::Relaxed)) };
    if this != 0 {
        let prev_res = unsafe { *((this + 0x28) as *const i32) };
        // k_EVoiceResultOK == 0; non-zero (e.g. k_EVoiceResultNoData == 3) means idle.
        if prev_res != 0 {
            let now = mono_ns();
            let last = VOICE_LAST_NS.with(|c| c.get());
            if last != 0 && now.saturating_sub(last) < 20_000_000 {
                count(C_VOICE_STEAM, false);
                return;
            }
            VOICE_LAST_NS.with(|c| c.set(now));
        } else {
            VOICE_LAST_NS.with(|c| c.set(mono_ns()));
        }
    }
    count(C_VOICE_STEAM, true);
    unsafe { orig(this, dt) };
}

// ---------------------------------------------------------------------------
// 14. Zero-copy `FHeightfieldDescription` borrow on Render Thread (5.2% active RT -> 0%)
// `FHeightfieldLightingViewInfo::SetupVisibleHeightfields` already caches the visible
// landscape `FHeightfieldDescription` inside `FSceneViewState` (+0x5F0), but on every
// cache hit it calls `FHeightfieldDescription::operator=`, deep-copying all ~529
// `TMap<FHeightfieldComponentTextures, TArray<FHeightfieldComponentDescription>>` entries
// into `FViewInfo::HeightfieldLightingViewInfo` (+0x1B50), only to destroy all 529 entries
// 2 ms later in `~FViewInfo()`.
// Every consumer of `FHeightfieldLightingViewInfo` is `const`. On a cache hit, we swap the
// 192-byte default-constructed empty `dst` with `src` (0 allocs, 0 hashes, ~20 ns) and swap
// it right back at entry to `FViewInfo::~FViewInfo()`.
// ---------------------------------------------------------------------------
pub(super) const SIZEOF_HF_DESC: usize = 192;
pub(super) const OFF_VIEW_INFO_HF: usize = 0x1B50;

pub(super) static SETUP_HF_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static HF_ASSIGN_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static VIEW_INFO_DTOR_ORIG: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
pub(super) struct BorrowedHf {
    pub(super) view: usize,
    pub(super) dst: usize,
    pub(super) src: usize,
}

pub(super) struct HfBorrowState {
    pub(super) in_setup: Option<(usize, usize)>, // (hf_this, view)
    pub(super) borrowed: Vec<BorrowedHf>,
}

impl HfBorrowState {
    const fn new() -> Self {
        Self { in_setup: None, borrowed: Vec::new() }
    }
}

thread_local! {
    static HF_BORROW: std::cell::RefCell<HfBorrowState> = const { std::cell::RefCell::new(HfBorrowState::new()) };
}

pub(super) unsafe extern "system" fn setup_visible_hf_hook(hf_this: usize, view: usize, rhi_cmd: usize) {
    let orig: unsafe extern "system" fn(usize, usize, usize) =
        unsafe { core::mem::transmute(SETUP_HF_ORIG.load(Ordering::Relaxed)) };
    let prev = HF_BORROW.with(|cell| {
        let mut st = cell.borrow_mut();
        let old = st.in_setup;
        st.in_setup = Some((hf_this, view));
        old
    });
    unsafe { orig(hf_this, view, rhi_cmd) };
    HF_BORROW.with(|cell| {
        cell.borrow_mut().in_setup = prev;
    });
}

pub(super) unsafe extern "system" fn hf_desc_assign_hook(dst: usize, src: usize) -> usize {
    let orig: unsafe extern "system" fn(usize, usize) -> usize =
        unsafe { core::mem::transmute(HF_ASSIGN_ORIG.load(Ordering::Relaxed)) };
    if dst != 0 && src != 0 && dst != src {
        enum Action {
            Borrow(usize),
            CopyFromActive(usize),
            Fallback,
        }
        let action = HF_BORROW.with(|cell| {
            let st = cell.borrow();
            let Some((hf_this, view)) = st.in_setup else {
                return Action::Fallback;
            };
            // Only intercept the cache-hit copy INTO `View.HeightfieldLightingViewInfo` (`dst == hf_this`),
            // and only when `dst` is currently empty (`Elements.ArrayNum == 0` at `dst + 0x78`).
            if dst != hf_this || view + OFF_VIEW_INFO_HF != dst {
                return Action::Fallback;
            }
            let dst_num = unsafe { *((dst + 0x78) as *const i32) };
            if dst_num != 0 {
                return Action::Fallback;
            }
            if let Some(active) = st.borrowed.iter().find(|b| b.src == src) {
                return Action::CopyFromActive(active.dst);
            }
            Action::Borrow(view)
        });
        match action {
            Action::Borrow(view) => {
                unsafe { core::ptr::swap_nonoverlapping(dst as *mut u8, src as *mut u8, SIZEOF_HF_DESC) };
                HF_BORROW.with(|cell| {
                    cell.borrow_mut().borrowed.push(BorrowedHf { view, dst, src });
                });
                count(C_HF_BORROW, false);
                return dst;
            }
            Action::CopyFromActive(active_dst) => {
                count(C_HF_BORROW, true);
                return unsafe { orig(dst, active_dst) };
            }
            Action::Fallback => {}
        }
    }
    count(C_HF_BORROW, true);
    unsafe { orig(dst, src) }
}

pub(super) unsafe extern "system" fn view_info_dtor_hook(view: usize) {
    let orig: unsafe extern "system" fn(usize) =
        unsafe { core::mem::transmute(VIEW_INFO_DTOR_ORIG.load(Ordering::Relaxed)) };
    if view != 0 {
        let restore = HF_BORROW.with(|cell| {
            let mut st = cell.borrow_mut();
            if let Some(pos) = st.borrowed.iter().position(|b| b.view == view) {
                Some(st.borrowed.swap_remove(pos))
            } else {
                None
            }
        });
        if let Some(b) = restore {
            unsafe { core::ptr::swap_nonoverlapping(b.dst as *mut u8, b.src as *mut u8, SIZEOF_HF_DESC) };
        }
    }
    unsafe { orig(view) };
}

// ---------------------------------------------------------------------------
// 15. UE4.12-style subtree-pruned, zero-alloc `SWidget::TickWidgetsRecursively` (~4–5% GT)
// UE4.5 walks every ~500–1,000 Slate widgets every frame, allocating a `TArray<FArrangedWidget>`
// and calling `OnArrangeChildren` + `FGeometry` math at every node even though ~95% of widgets
// (`SBorder`, `SBox`, `STextBlock`, `SImage`, `SOverlay`, `SConstraintCanvas`) inherit the
// empty `SWidget::Tick` (`ret` @ 0x0011fc00) and have zero ticking descendants.
//
// Our replacement:
// - Skips empty `SWidget::Tick` calls and skips leaf widgets (`vt[55] == empty`) in ~1 ns.
// - Memoizes per-frame `subtree_has_tick_descendant(widget)` via `SWidget::GetChildren()`
//   (vtable slot 37) + `FChildren::Num/GetChildAt` (slots 0/1) — zero geometry math!
// - Calls `OnArrangeChildren` (slot 55) ONLY on the ~8–15 container ancestors that actually
//   lead to ticking widgets, reusing a thread-local pool of `FArrangedChildren` buffers
//   (zero `GMalloc` heap allocations per frame).
// 100% visually & behaviorally identical: every widget with a `Tick` override receives the
// exact same `FGeometry` every frame.
// ---------------------------------------------------------------------------
pub(super) static SWIDGET_EMPTY_TICK_ADDR: AtomicUsize = AtomicUsize::new(0);
pub(super) static EVISIBILITY_ALL_ADDR: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
pub(super) struct FArrangedChildrenRaw {
    pub(super) visibility: u32,
    pub(super) _pad: u32,
    pub(super) data: *mut FArrangedWidgetRaw,
    pub(super) num: i32,
    pub(super) max: i32,
}

const _: () = assert!(core::mem::size_of::<FArrangedWidgetRaw>() == 0x48);
const _: () = assert!(core::mem::size_of::<FArrangedChildrenRaw>() == 0x18);

pub(super) struct SlateTickScratch {
    pub(super) frame: u64,
    pub(super) memo: std::collections::HashMap<usize, bool>,
    pub(super) pool: Vec<FArrangedChildrenRaw>,
}

impl SlateTickScratch {
    pub(super) fn new() -> Self {
        Self {
            frame: u64::MAX,
            memo: std::collections::HashMap::with_capacity(512),
            pool: Vec::with_capacity(16),
        }
    }
}

thread_local! {
    static SLATE_TICK_SCRATCH: std::cell::RefCell<SlateTickScratch> =
        std::cell::RefCell::new(SlateTickScratch::new());
}

pub(super) unsafe fn subtree_has_tick_descendant(
    widget: usize,
    empty_fn: usize,
    sp_dtor: unsafe extern "system" fn(*mut TSharedPtrRaw),
    depth: u32,
) -> bool {
    if widget == 0 || depth >= 64 {
        return false;
    }
    if let Some(cached) = SLATE_TICK_SCRATCH.with(|c| c.borrow().memo.get(&widget).copied()) {
        return cached;
    }
    let vt = unsafe { *(widget as *const *const usize) };
    // Leaf widget check (`SLeafWidget::OnArrangeChildren` is empty `ret`).
    if unsafe { *vt.add(55) } == empty_fn {
        SLATE_TICK_SCRATCH.with(|c| {
            c.borrow_mut().memo.insert(widget, false);
        });
        return false;
    }
    // SWidget::GetChildren() at vtable slot 37.
    let get_children: unsafe extern "system" fn(usize) -> usize = unsafe { core::mem::transmute(*vt.add(37)) };
    let children = unsafe { get_children(widget) };
    if children == 0 {
        SLATE_TICK_SCRATCH.with(|c| {
            c.borrow_mut().memo.insert(widget, false);
        });
        return false;
    }
    let cvt = unsafe { *(children as *const *const usize) };
    let num_fn: unsafe extern "system" fn(usize) -> i32 = unsafe { core::mem::transmute(*cvt) };
    let n = unsafe { num_fn(children) };
    if n <= 0 {
        SLATE_TICK_SCRATCH.with(|c| {
            c.borrow_mut().memo.insert(widget, false);
        });
        return false;
    }
    let get_at: unsafe extern "system" fn(usize, *mut TSharedPtrRaw, i32) -> *mut TSharedPtrRaw =
        unsafe { core::mem::transmute(*cvt.add(1)) };
    let mut found = false;
    for i in 0..n {
        let mut sp = TSharedPtrRaw { ptr: core::ptr::null_mut(), ref_ctrl: core::ptr::null_mut() };
        unsafe { get_at(children, &mut sp, i) };
        let child = sp.ptr as usize;
        let child_has = if child != 0 {
            let child_vt = unsafe { *(child as *const *const usize) };
            if unsafe { *child_vt.add(2) } != empty_fn {
                true
            } else if unsafe { *child_vt.add(55) } == empty_fn {
                false
            } else {
                unsafe { subtree_has_tick_descendant(child, empty_fn, sp_dtor, depth + 1) }
            }
        } else {
            false
        };
        unsafe { sp_dtor(&mut sp) };
        if child_has {
            found = true;
            break;
        }
    }
    SLATE_TICK_SCRATCH.with(|c| {
        c.borrow_mut().memo.insert(widget, found);
    });
    found
}

pub(super) unsafe extern "system" fn tick_widgets_recursively_fast(
    widget: usize,
    geom: *const c_void,
    current_time: f64,
    delta_time: f32,
) {
    if widget == 0 {
        return;
    }
    let empty_fn = SWIDGET_EMPTY_TICK_ADDR.load(Ordering::Relaxed);
    let sp_dtor_addr = SHARED_SWIDGET_DTOR_ADDR.load(Ordering::Relaxed);
    let sp_dtor: unsafe extern "system" fn(*mut TSharedPtrRaw) = unsafe { core::mem::transmute(sp_dtor_addr) };

    let frame = gframe_counter();
    SLATE_TICK_SCRATCH.with(|c| {
        let mut st = c.borrow_mut();
        if st.frame != frame {
            st.frame = frame;
            st.memo.clear();
        }
    });

    let vt = unsafe { *(widget as *const *const usize) };
    let tick_fn_addr = unsafe { *vt.add(2) };
    if tick_fn_addr != empty_fn {
        let tick_fn: unsafe extern "system" fn(usize, *const c_void, f64, f32) =
            unsafe { core::mem::transmute(tick_fn_addr) };
        unsafe { tick_fn(widget, geom, current_time, delta_time) };
    }

    let arrange_addr = unsafe { *vt.add(55) };
    if arrange_addr == empty_fn {
        count(C_SLATE_TICK_PRUNE, false);
        return;
    }

    if !unsafe { subtree_has_tick_descendant(widget, empty_fn, sp_dtor, 0) } {
        count(C_SLATE_TICK_PRUNE, false);
        return;
    }
    count(C_SLATE_TICK_PRUNE, true);

    let evis_all = unsafe { *(EVISIBILITY_ALL_ADDR.load(Ordering::Relaxed) as *const u32) };
    let mut arranged = SLATE_TICK_SCRATCH.with(|c| {
        c.borrow_mut().pool.pop().unwrap_or(FArrangedChildrenRaw {
            visibility: evis_all,
            _pad: 0,
            data: core::ptr::null_mut(),
            num: 0,
            max: 0,
        })
    });
    arranged.visibility = evis_all;
    arranged.num = 0;

    let arrange_fn: unsafe extern "system" fn(usize, *const c_void, *mut FArrangedChildrenRaw) =
        unsafe { core::mem::transmute(arrange_addr) };
    unsafe { arrange_fn(widget, geom, &mut arranged) };

    let n = arranged.num;
    if n > 0 && !arranged.data.is_null() {
        for i in 0..(n as usize) {
            let aw = unsafe { &*arranged.data.add(i) };
            let child = aw.widget.ptr as usize;
            if child == 0 {
                continue;
            }
            let child_vt = unsafe { *(child as *const *const usize) };
            let need = unsafe { *child_vt.add(2) } != empty_fn
                || (unsafe { *child_vt.add(55) } != empty_fn
                    && unsafe { subtree_has_tick_descendant(child, empty_fn, sp_dtor, 0) });
            if need {
                unsafe {
                    tick_widgets_recursively_fast(
                        child,
                        &aw.geom as *const [u8; 52] as *const c_void,
                        current_time,
                        delta_time,
                    );
                }
            } else {
                count(C_SLATE_TICK_PRUNE, false);
            }
        }
        for i in 0..(n as usize) {
            let aw = unsafe { &mut *arranged.data.add(i) };
            unsafe { sp_dtor(&mut aw.widget) };
        }
        arranged.num = 0;
    }

    SLATE_TICK_SCRATCH.with(|c| {
        let mut st = c.borrow_mut();
        if st.pool.len() < 32 {
            st.pool.push(arranged);
        } else if !arranged.data.is_null() {
            let ffree = FMEM_FREE_ADDR.load(Ordering::Relaxed);
            if ffree != 0 {
                let f: unsafe extern "system" fn(*mut c_void) = unsafe { core::mem::transmute(ffree) };
                unsafe { f(arranged.data as *mut c_void) };
            }
        }
    });
}

// ---------------------------------------------------------------------------
// 16. Cached-bone `UPhysicsAsset::CalcAABB` (1.7% GT at 74 dinos -> ~8-10% at 300 tames)
// Stock `UPhysicsAsset::CalcAABB` heap-allocates a `TArray<int>`, calls
// `USkinnedMeshComponent::GetBoneIndex(FName)` + `GetBoneTransform(int)` +
// `FKAggregateGeom::CalcAABB` (walking every sphere/box/capsule/convex hull) on every
// physics body of every dino on every single frame — even though `(BoneIndex, LocalAABB)`
// is invariant for a given `(UPhysicsAsset, USkeletalMesh)`.
//
// Our replacement caches `Vec<(bone_idx, local_center, local_extent)>` per
// `(UPhysicsAsset, USkeletalMesh)` species in a lock-free thread-local map (keyed with
// UObject InternalIndex + NamePrivate to be 100% immune to GC address reuse), transforms
// each body's local AABB directly via `SpaceBases[bone_idx]` into component space, and
// applies `ComponentToWorld` ONCE at the end. Zero heap allocs, zero FName bone lookups,
// zero shape loops, 100% conservative animated bounds every frame.
// ---------------------------------------------------------------------------
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct FBoxRaw {
    pub(super) min: [f32; 3],
    pub(super) max: [f32; 3],
    pub(super) is_valid: u8,
    pub(super) _pad: [u8; 3],
}
const _: () = assert!(core::mem::size_of::<FBoxRaw>() == 28);

#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub(super) struct FTransformRaw {
    pub(super) rot: [f32; 4],   // [x, y, z, w]
    pub(super) trans: [f32; 4], // [x, y, z, _]
    pub(super) scale: [f32; 4], // [x, y, z, _]
}
const _: () = assert!(core::mem::size_of::<FTransformRaw>() == 48);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PhysAabbCacheKey {
    pub(super) asset_ptr: usize,
    pub(super) asset_idx: i32,
    pub(super) asset_name: u64,
    pub(super) mesh_ptr: usize,
    pub(super) mesh_idx: i32,
    pub(super) mesh_name: u64,
    pub(super) consider_all: bool,
    pub(super) body_num: i32,
    pub(super) bounds_num: i32,
}

#[derive(Clone, Copy)]
pub(super) struct CachedBodyAabb {
    pub(super) bone_idx: i32,
    pub(super) center: [f32; 3],
    pub(super) extent: [f32; 3],
}

pub(super) static PHYS_CALC_AABB_ORIG: AtomicUsize = AtomicUsize::new(0);
pub(super) static SKINNED_GET_BONE_IDX_ADDR: AtomicUsize = AtomicUsize::new(0);
pub(super) static AGG_GEOM_CALC_AABB_ADDR: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static PHYS_AABB_CACHE: std::cell::RefCell<std::collections::HashMap<PhysAabbCacheKey, Vec<CachedBodyAabb>>> =
        std::cell::RefCell::new(std::collections::HashMap::with_capacity(128));
}

/// Transforms a local AABB `(center, extent)` by `FTransformRaw` (scale -> rotate -> translate)
/// and returns `(world_min, world_max)`.
#[inline]
pub(super) fn transform_aabb(tm: &FTransformRaw, center: [f32; 3], extent: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let cx = center[0] * tm.scale[0];
    let cy = center[1] * tm.scale[1];
    let cz = center[2] * tm.scale[2];
    let ex = (extent[0] * tm.scale[0]).abs();
    let ey = (extent[1] * tm.scale[1]).abs();
    let ez = (extent[2] * tm.scale[2]).abs();

    let (qx, qy, qz, qw) = (tm.rot[0], tm.rot[1], tm.rot[2], tm.rot[3]);
    let (xx, yy, zz) = (qx * qx, qy * qy, qz * qz);
    let (xy, xz, yz) = (qx * qy, qx * qz, qy * qz);
    let (wx, wy, wz) = (qw * qx, qw * qy, qw * qz);

    let m00 = 1.0 - 2.0 * (yy + zz);
    let m01 = 2.0 * (xy - wz);
    let m02 = 2.0 * (xz + wy);
    let m10 = 2.0 * (xy + wz);
    let m11 = 1.0 - 2.0 * (xx + zz);
    let m12 = 2.0 * (yz - wx);
    let m20 = 2.0 * (xz - wy);
    let m21 = 2.0 * (yz + wx);
    let m22 = 1.0 - 2.0 * (xx + yy);

    let tcx = m00 * cx + m01 * cy + m02 * cz + tm.trans[0];
    let tcy = m10 * cx + m11 * cy + m12 * cz + tm.trans[1];
    let tcz = m20 * cx + m21 * cy + m22 * cz + tm.trans[2];

    let tex = m00.abs() * ex + m01.abs() * ey + m02.abs() * ez;
    let tey = m10.abs() * ex + m11.abs() * ey + m12.abs() * ez;
    let tez = m20.abs() * ex + m21.abs() * ey + m22.abs() * ez;

    ([tcx - tex, tcy - tey, tcz - tez], [tcx + tex, tcy + tey, tcz + tez])
}

pub(super) unsafe fn build_cached_phys_bodies(
    _asset: *const u8,
    skel: *const u8,
    consider_all: bool,
    body_data: *const *const u8,
    body_num: i32,
    bounds_data: *const i32,
    bounds_num: i32,
) -> Vec<CachedBodyAabb> {
    let get_bone_idx: unsafe extern "system" fn(*const u8, u64) -> i32 =
        unsafe { core::mem::transmute(SKINNED_GET_BONE_IDX_ADDR.load(Ordering::Relaxed)) };
    let agg_calc_aabb: unsafe extern "system" fn(*const u8, *mut FBoxRaw, *const FTransformRaw) -> *mut FBoxRaw =
        unsafe { core::mem::transmute(AGG_GEOM_CALC_AABB_ADDR.load(Ordering::Relaxed)) };

    let identity = FTransformRaw {
        rot: [0.0, 0.0, 0.0, 1.0],
        trans: [0.0, 0.0, 0.0, 0.0],
        scale: [1.0, 1.0, 1.0, 0.0],
    };

    let count = if consider_all { body_num } else { bounds_num };
    let mut out = Vec::with_capacity(count.max(0) as usize);
    if count <= 0 || body_data.is_null() || (!consider_all && bounds_data.is_null()) {
        return out;
    }

    for i in 0..(count as usize) {
        let body_idx = if consider_all { i as i32 } else { unsafe { *bounds_data.add(i) } };
        if body_idx < 0 || body_idx >= body_num {
            continue;
        }
        let bs = unsafe { *body_data.add(body_idx as usize) };
        if bs.is_null() {
            continue;
        }
        // UBodySetup::bConsiderForBounds is bit 1 at +0x7C.
        if (unsafe { *bs.add(0x7C) } & 2) == 0 {
            continue;
        }
        // UBodySetup::BoneName is FName (8B) at +0x70.
        let bone_name = unsafe { *(bs.add(0x70) as *const u64) };
        let bone_idx = unsafe { get_bone_idx(skel, bone_name) };
        if bone_idx < 0 {
            continue;
        }
        let mut local_box = FBoxRaw { min: [0.0; 3], max: [0.0; 3], is_valid: 0, _pad: [0; 3] };
        // UBodySetup::AggGeom is at +0x28.
        unsafe { agg_calc_aabb(bs.add(0x28), &mut local_box, &identity) };
        if local_box.is_valid == 0 {
            continue;
        }
        let center = [
            0.5 * (local_box.min[0] + local_box.max[0]),
            0.5 * (local_box.min[1] + local_box.max[1]),
            0.5 * (local_box.min[2] + local_box.max[2]),
        ];
        let extent = [
            0.5 * (local_box.max[0] - local_box.min[0]),
            0.5 * (local_box.max[1] - local_box.min[1]),
            0.5 * (local_box.max[2] - local_box.min[2]),
        ];
        out.push(CachedBodyAabb { bone_idx, center, extent });
    }
    out
}

pub(super) unsafe extern "system" fn phys_asset_calc_aabb_hook(
    asset: *const u8,
    out_box: *mut FBoxRaw,
    skel: *const u8,
) -> *mut FBoxRaw {
    let orig: unsafe extern "system" fn(*const u8, *mut FBoxRaw, *const u8) -> *mut FBoxRaw =
        unsafe { core::mem::transmute(PHYS_CALC_AABB_ORIG.load(Ordering::Relaxed)) };
    if asset.is_null() || out_box.is_null() || skel.is_null() {
        count(C_PHYS_CALC_AABB, true);
        return unsafe { orig(asset, out_box, skel) };
    }

    // MasterPoseComponent (`TWeakObjectPtr` at +0x6C0: ObjectIndex >= 0 when set) or missing
    // SkeletalMesh/SpaceBases -> original.
    if unsafe { *(skel.add(0x6C0) as *const i32) } >= 0 {
        count(C_PHYS_CALC_AABB, true);
        return unsafe { orig(asset, out_box, skel) };
    }
    let mesh = unsafe { *(skel.add(0x690) as *const *const u8) };
    let space_bases_ptr = unsafe { *(skel.add(0x698) as *const *const FTransformRaw) };
    let space_bases_num = unsafe { *(skel.add(0x6A0) as *const i32) };
    if mesh.is_null() || space_bases_ptr.is_null() || space_bases_num <= 0 {
        count(C_PHYS_CALC_AABB, true);
        return unsafe { orig(asset, out_box, skel) };
    }

    // Non-uniform ComponentToWorld scale check (exact match to 030360b3..03036113, eps = 1e-4).
    let c2w = unsafe { &*(skel.add(0xE0) as *const FTransformRaw) };
    const SCALE_EPS: f32 = 1e-4;
    if (c2w.scale[0] - c2w.scale[1]).abs() >= SCALE_EPS || (c2w.scale[1] - c2w.scale[2]).abs() >= SCALE_EPS {
        count(C_PHYS_CALC_AABB, true);
        return unsafe { orig(asset, out_box, skel) };
    }
    let c2w_scale_det = c2w.scale[0] * c2w.scale[1] * c2w.scale[2];

    let consider_all = (unsafe { *skel.add(0x750) } & 4) != 0;
    let body_data = unsafe { *(asset.add(0x28) as *const *const *const u8) };
    let body_num = unsafe { *(asset.add(0x30) as *const i32) };
    let bounds_data = unsafe { *(asset.add(0x38) as *const *const i32) };
    let bounds_num = unsafe { *(asset.add(0x40) as *const i32) };

    let key = PhysAabbCacheKey {
        asset_ptr: asset as usize,
        asset_idx: unsafe { *(asset.add(0x0C) as *const i32) },
        asset_name: unsafe { *(asset.add(0x18) as *const u64) },
        mesh_ptr: mesh as usize,
        mesh_idx: unsafe { *(mesh.add(0x0C) as *const i32) },
        mesh_name: unsafe { *(mesh.add(0x18) as *const u64) },
        consider_all,
        body_num,
        bounds_num,
    };

    let mut cs_min = [f32::INFINITY; 3];
    let mut cs_max = [f32::NEG_INFINITY; 3];
    let mut has_any = false;

    PHYS_AABB_CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        if map.len() > 2048 {
            map.clear();
        }
        let bodies = map.entry(key).or_insert_with(|| unsafe {
            build_cached_phys_bodies(asset, skel, consider_all, body_data, body_num, bounds_data, bounds_num)
        });
        for body in bodies.iter() {
            if body.bone_idx >= space_bases_num {
                continue;
            }
            let bone_cs = unsafe { &*space_bases_ptr.add(body.bone_idx as usize) };
            let det = bone_cs.scale[0] * bone_cs.scale[1] * bone_cs.scale[2] * c2w_scale_det;
            if det.abs() <= SCALE_EPS {
                continue;
            }
            let (bmin, bmax) = transform_aabb(bone_cs, body.center, body.extent);
            for k in 0..3 {
                if bmin[k] < cs_min[k] {
                    cs_min[k] = bmin[k];
                }
                if bmax[k] > cs_max[k] {
                    cs_max[k] = bmax[k];
                }
            }
            has_any = true;
        }
    });

    if !has_any {
        unsafe {
            *out_box = FBoxRaw { min: [0.0; 3], max: [0.0; 3], is_valid: 0, _pad: [0; 3] };
        }
    } else {
        let cs_center = [
            0.5 * (cs_min[0] + cs_max[0]),
            0.5 * (cs_min[1] + cs_max[1]),
            0.5 * (cs_min[2] + cs_max[2]),
        ];
        let cs_extent = [
            0.5 * (cs_max[0] - cs_min[0]),
            0.5 * (cs_max[1] - cs_min[1]),
            0.5 * (cs_max[2] - cs_min[2]),
        ];
        let (wmin, wmax) = transform_aabb(c2w, cs_center, cs_extent);
        unsafe {
            *out_box = FBoxRaw { min: wmin, max: wmax, is_valid: 1, _pad: [0; 3] };
        }
    }
    count(C_PHYS_CALC_AABB, false);
    out_box
}

// ---------------------------------------------------------------------------
// 17. Zero-assert leaf `FWeakObjectPtr::IsValid` & `FWeakObjectPtr::Get` (~1.5% GT self)
// Stock Shipping ShooterGame.exe compiles `GUObjectArray` with DO_CHECK=1, turning both
// `FWeakObjectPtr::IsValid` (439 B) and `FWeakObjectPtr::Get` (337 B) into 6-spill stack
// frames with 4 `FDebug::AssertFailed` branches per call. Our pure-Rust leaf replacements
// read `GUObjectArray.ObjObjects` directly with zero asserts and exact bit-for-bit flags.

// `UObject` of class `C` to interface `I` is immutable for `(C, I)`, so a 256-slot
// thread-local direct-mapped table replaces the nested `SuperStruct`/`Interfaces` walk.
// ---------------------------------------------------------------------------
pub(super) static GET_INTERFACE_ORIG: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
pub(super) struct IfaceCacheSlot {
    pub(super) cls: usize,
    pub(super) iface: usize,
    pub(super) cls_idx: i32,
    pub(super) iface_idx: i32,
    pub(super) offset: i32, // -1 = does not implement, >= 0 = byte offset from `obj`
}

impl IfaceCacheSlot {
    const EMPTY: Self = Self { cls: 0, iface: 0, cls_idx: 0, iface_idx: 0, offset: -1 };
}

thread_local! {
    static IFACE_CACHE: std::cell::RefCell<[IfaceCacheSlot; 256]> =
        const { std::cell::RefCell::new([IfaceCacheSlot::EMPTY; 256]) };
}

#[inline]
pub(super) fn iface_slot_idx(cls: usize, iface: usize) -> usize {
    let h = cls.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ iface.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (h >> 56) as usize
}

pub(super) unsafe extern "system" fn get_interface_addr_hook(obj: *mut u8, iface: *const u8) -> *mut u8 {
    let orig: unsafe extern "system" fn(*mut u8, *const u8) -> *mut u8 =
        unsafe { core::mem::transmute(GET_INTERFACE_ORIG.load(Ordering::Relaxed)) };
    if obj.is_null() || iface.is_null() {
        return core::ptr::null_mut();
    }
    let cls = unsafe { *(obj.add(0x10) as *const usize) };
    if cls == 0 {
        count(C_GET_INTERFACE, true);
        return unsafe { orig(obj, iface) };
    }
    let cls_idx = unsafe { *((cls + 0x0C) as *const i32) };
    let iface_addr = iface as usize;
    let iface_idx = unsafe { *(iface.add(0x0C) as *const i32) };
    let slot = iface_slot_idx(cls, iface_addr);

    let hit = IFACE_CACHE.with(|c| {
        let e = c.borrow()[slot];
        if e.cls == cls && e.iface == iface_addr && e.cls_idx == cls_idx && e.iface_idx == iface_idx {
            Some(e.offset)
        } else {
            None
        }
    });
    if let Some(off) = hit {
        count(C_GET_INTERFACE, false);
        return if off < 0 { core::ptr::null_mut() } else { unsafe { obj.add(off as usize) } };
    }

    count(C_GET_INTERFACE, true);
    let res = unsafe { orig(obj, iface) };
    let off = if res.is_null() {
        -1i32
    } else {
        let delta = (res as usize).wrapping_sub(obj as usize);
        if delta <= 0x10_0000 { delta as i32 } else { return res }
    };
    IFACE_CACHE.with(|c| {
        c.borrow_mut()[slot] = IfaceCacheSlot { cls, iface: iface_addr, cls_idx, iface_idx, offset: off };
    });
    res
}

// ---------------------------------------------------------------------------
// 19. Stationary-tame `UCharacterMovementComponent::FindFloor` 250 ms / 0.5 cm cache
// Every parked dino/tame standing still on a base/ground runs `FindFloor` -> PhysX
// `GeomSweepSingle` every tick (300 tames x 120 Hz = 36,000 sweeps/sec). When
// `bZeroDelta == true`, `DownwardSweepResult == null`, `!bForceNextFloorCheck`,
// `CurrentFloor` is already blocking+walkable, and `CurrentFloor.HitResult.Component`
// is STILL valid (so demolishing a foundation triggers an immediate re-sweep on that
// exact tick!), skip redundant sweeps for 250 ms while `CapsuleLocation` moves < 0.5 cm.
// ---------------------------------------------------------------------------
pub(super) static FIND_FLOOR_ORIG: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
pub(super) struct FindFloorEntry {
    pub(super) comp_ptr: usize,
    pub(super) comp_idx: i32,
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) z: f32,
    pub(super) last_ns: u64,
}

thread_local! {
    static FIND_FLOOR_CACHE: std::cell::RefCell<std::collections::HashMap<usize, FindFloorEntry>> =
        std::cell::RefCell::new(std::collections::HashMap::with_capacity(512));
}

pub(super) unsafe extern "system" fn find_floor_hook(
    cmc: *const u8,
    capsule_loc: *const FVector,
    out_floor: *mut u8,
    zero_delta: u8,
    downward_sweep: *const u8,
) {
    let orig: unsafe extern "system" fn(*const u8, *const FVector, *mut u8, u8, *const u8) =
        unsafe { core::mem::transmute(FIND_FLOOR_ORIG.load(Ordering::Relaxed)) };
    if cmc.is_null()
        || capsule_loc.is_null()
        || out_floor.is_null()
        || zero_delta == 0
        || !downward_sweep.is_null()
        || out_floor as usize != (cmc as usize).wrapping_add(0x2F8)
    {
        count(C_FIND_FLOOR, true);
        unsafe { orig(cmc, capsule_loc, out_floor, zero_delta, downward_sweep) };
        return;
    }

    // bForceNextFloorCheck is bit 25 (0x0200_0000) at UCharacterMovementComponent + 0x244.
    let flags_244 = unsafe { *(cmc.add(0x244) as *const u32) };
    if (flags_244 & 0x0200_0000) != 0 {
        count(C_FIND_FLOOR, true);
        unsafe { orig(cmc, capsule_loc, out_floor, zero_delta, downward_sweep) };
        return;
    }

    // FFindFloorResult +0x00: bit 0 = bBlockingHit, bit 2 = bWalkableFloor -> both must be set.
    let floor_flags = unsafe { *(out_floor as *const u32) };
    let guobj = GUOBJECT_ARRAY_ADDR.load(Ordering::Relaxed);
    if (floor_flags & 0x5) == 0x5
        && guobj != 0
        && unsafe { weak_ptr_is_valid_impl(guobj, cmc.add(0x368) as *const i32, 0, 0) } != 0
    {
        let pos = unsafe { *capsule_loc };
        let now = mono_ns();
        let comp_idx = unsafe { *(cmc.add(0x0C) as *const i32) };
        let key = cmc as usize;
        const REFRESH_NS: u64 = 250_000_000;
        const MAX_DIST_SQ: f32 = 0.5 * 0.5;

        let skip = FIND_FLOOR_CACHE.with(|c| {
            let mut map = c.borrow_mut();
            if map.len() > 4096 {
                map.clear();
            }
            if let Some(e) = map.get(&key) {
                if e.comp_ptr == key && e.comp_idx == comp_idx && now.saturating_sub(e.last_ns) < REFRESH_NS {
                    let (dx, dy, dz) = (pos.x - e.x, pos.y - e.y, pos.z - e.z);
                    if dx * dx + dy * dy + dz * dz < MAX_DIST_SQ {
                        return true;
                    }
                }
            }
            map.insert(key, FindFloorEntry { comp_ptr: key, comp_idx, x: pos.x, y: pos.y, z: pos.z, last_ns: now });
            false
        });
        if skip {
            count(C_FIND_FLOOR, false);
            return;
        }
    }

    count(C_FIND_FLOOR, true);
    unsafe { orig(cmc, capsule_loc, out_floor, zero_delta, downward_sweep) };
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn func_dispatch_table_invalidates_on_reused_class() {
        let tbl = FuncDispatchTable::new();
        tbl.insert(0x1000, 42, 10, 0xaaaa, 1, 0x9999);
        assert_eq!(tbl.lookup(0x1000, 42, 10, 0xaaaa, 1), Some(0x9999));
        // Separate include_super flag keys cleanly and negative (0) lookups cache too.
        assert_eq!(tbl.lookup(0x1000, 42, 10, 0xaaaa, 0), None);
        tbl.insert(0x1000, 42, 10, 0xaaaa, 0, 0);
        assert_eq!(tbl.lookup(0x1000, 42, 10, 0xaaaa, 0), Some(0));
        // If GC recycles 0x1000 with a different class NamePrivate or FuncMap count, lookup misses.
        assert_eq!(tbl.lookup(0x1000, 99, 10, 0xaaaa, 1), None);
        assert_eq!(tbl.lookup(0x1000, 42, 11, 0xaaaa, 1), None);
        // Re-inserting updated metadata swings the slot cleanly.
        tbl.insert(0x1000, 99, 10, 0xaaaa, 1, 0x7777);
        assert_eq!(tbl.lookup(0x1000, 99, 10, 0xaaaa, 1), Some(0x7777));
    }


    #[test]
    fn move_gate_and_ui_geom_cache_skip_unchanged_and_fire_on_change() {
        let mut mg = MoveGate::new();
        let p0 = FVector { x: 100.0, y: 200.0, z: 0.0 };
        assert!(!mg.should_skip(0x1, p0, 1_000_000_000, 2_000_000_000, 250.0 * 250.0));
        assert!(mg.should_skip(0x1, FVector { x: 150.0, y: 200.0, z: 0.0 }, 2_000_000_000, 2_000_000_000, 250.0 * 250.0));
        // Move > 250 cm triggers immediately
        assert!(!mg.should_skip(0x1, FVector { x: 500.0, y: 200.0, z: 0.0 }, 2_100_000_000, 2_000_000_000, 250.0 * 250.0));
        // Timeout >= 2 s triggers refresh
        assert!(!mg.should_skip(0x1, FVector { x: 500.0, y: 200.0, z: 0.0 }, 4_200_000_000, 2_000_000_000, 250.0 * 250.0));

        let mut ugc = UiGeomCache::new();
        let g1 = [1u8; 52];
        let mut g2 = [1u8; 52];
        g2[4] = 9;
        assert_eq!(ugc.get(0x2000), None);
        ugc.save(0x2000, g1, 100_000_000);
        assert_eq!(ugc.get(0x2000), Some(g1));
        ugc.save(0x2000, g2, 210_000_000);
        assert_eq!(ugc.get(0x2000), Some(g2));
    }

    #[test]
    fn stasis_cache_skips_stationary_and_fires_on_move_or_timeout() {
        let mut sc = StasisCache::new();
        let p0 = FVector { x: 1000.0, y: 2000.0, z: 0.0 };
        assert!(!sc.should_skip(0x1, 0xA, p0, 10.0)); // first call runs
        assert!(sc.should_skip(0x1, 0xA, FVector { x: 1050.0, y: 2000.0, z: 0.0 }, 10.05)); // <250cm & <0.25s -> skip
        assert!(!sc.should_skip(0x1, 0xA, FVector { x: 1400.0, y: 2000.0, z: 0.0 }, 10.06)); // moved >250cm -> runs immediately
        assert!(sc.should_skip(0x1, 0xA, FVector { x: 1400.0, y: 2000.0, z: 0.0 }, 10.20)); // stationary <0.25s -> skip
        assert!(!sc.should_skip(0x1, 0xA, FVector { x: 1400.0, y: 2000.0, z: 0.0 }, 10.35)); // >0.25s elapsed -> refreshes
    }


    #[test]
    fn transform_aabb_matches_exact_8_corner_quat_transform() {
        // 90 deg around Z: (x, y, z) -> (-y, x, z), scale 2.0, translate (10, 20, 30)
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let tm = FTransformRaw {
            rot: [0.0, 0.0, s, s],
            trans: [10.0, 20.0, 30.0, 0.0],
            scale: [2.0, 2.0, 2.0, 0.0],
        };
        let center = [1.0, 2.0, 3.0];
        let extent = [0.5, 1.5, 2.0];
        let (got_min, got_max) = transform_aabb(&tm, center, extent);

        // Compute exact bounding box over all 8 corners using FQuat::RotateVector formula.
        let mut want_min = [f32::INFINITY; 3];
        let mut want_max = [f32::NEG_INFINITY; 3];
        for sx in [-1.0f32, 1.0] {
            for sy in [-1.0f32, 1.0] {
                for sz in [-1.0f32, 1.0] {
                    let vx = (center[0] + sx * extent[0]) * tm.scale[0];
                    let vy = (center[1] + sy * extent[1]) * tm.scale[1];
                    let vz = (center[2] + sz * extent[2]) * tm.scale[2];
                    // q = (0, 0, s, s) rotates (vx, vy, vz) -> (-vy, vx, vz)
                    let px = -vy + tm.trans[0];
                    let py = vx + tm.trans[1];
                    let pz = vz + tm.trans[2];
                    let p = [px, py, pz];
                    for k in 0..3 {
                        want_min[k] = want_min[k].min(p[k]);
                        want_max[k] = want_max[k].max(p[k]);
                    }
                }
            }
        }
        for k in 0..3 {
            assert!((got_min[k] - want_min[k]).abs() < 1e-4, "min[{k}]: got {} want {}", got_min[k], want_min[k]);
            assert!((got_max[k] - want_max[k]).abs() < 1e-4, "max[{k}]: got {} want {}", got_max[k], want_max[k]);
        }
    }

}
