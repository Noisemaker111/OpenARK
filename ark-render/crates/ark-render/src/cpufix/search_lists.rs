//! Physics searches for creatures stop walking the ground, trees and buildings.
//!
//! PhysX keeps two lists: objects that never move and objects that can. An "object" search in ARK names the types it
//! wants (`FCollisionObjectQueryParams`) but still asks for both lists, so every frame the name-tag sweep (60 units
//! thick, 240 m long, `APrimalCharacter::ForceUpdateAimedCharacters`) visits all the terrain, foliage and base pieces
//! in its way only for ARK's filter to turn each one down by its type.
//!
//! This knows which types the never-moving objects have. A search that names none of them asks for the moving list only.
//! In an object search every hit is reported on its own (`CalcQueryHitType` gives "touch" or "block" from the type alone),
//! so the hits are the ones the full search finds, in the same order.
//!
//! The types come from the objects themselves, never from a list written here: a census of every scene when we attach,
//! then each `PxShape::setQueryFilterData` on an object that never moves. A type is never taken back. If a mod makes a
//! statue of type `DinoPawn`, searches for `DinoPawn` ask for both lists again from that moment.
//!
//! `ARK_SEARCH_CHECK=1` proves it in the real game: it runs searches in turn as stock, narrowed, and as stock while
//! counting never-moving objects the filter let through (must stay 0), and logs the counts and both times.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::time::Instant;

use game_toolkit::call::{fn_addr, transmute_addr};
use game_toolkit::ptr::{DefaultUserAddr, GamePtr};

use crate::opt_registry::{self, ids};

const SYM_WORLD: &str = "?GWorld@@3VUWorldProxy@@A";
const SYM_SCENE: &str = "?GetPhysXSceneFromIndex@@YAPEAVPxScene@physx@@H@Z";
const SYM_PRE_FILTER: &str = "?preFilter@FPxQueryFilterCallback@@UEAA?AW4Enum@PxQueryHitType@physx@@AEBUPxFilterData@4@PEBVPxShape@4@PEBVPxRigidActor@4@AEAV?$PxFlags@W4Enum@PxHitFlag@physx@@G@4@@Z";

/// `UWorld::PhysicsScene`, and in `FPhysScene` the count and the numbers of its PhysX scenes (client PDB).
const WORLD_PHYSICS: usize = 0x4b8;
const PHYSICS_COUNT: usize = 0x04;
const PHYSICS_INDEX: usize = 0x20;

/// `PxScene` slots, from ARK's own calls: `RaycastMulti` 02ebd67f, `GeomSweepMulti_PhysX` 02ee1729 and 02ee15a1,
/// `GeomOverlapMulti_PhysX` 02ee1ed0, 02ee1f50.
mod scene {
    pub const RAYCAST: usize = 0x2c8;
    pub const SWEEP: usize = 0x2d0;
    pub const OVERLAP: usize = 0x2d8;
    pub const LOCK_READ: usize = 0x320;
    pub const UNLOCK_READ: usize = 0x328;
}
/// `PxShape` slots: set at 02ed06c9 and 03016c38, get at 02ebc81b. `getActor` has no call in ARK's code, so the census
/// checks it against the owner PhysX itself reports for every shape before anything relies on it.
mod shape {
    pub const GET_ACTOR: usize = 0x80;
    pub const SET_QUERY_FILTER: usize = 0xa8;
    pub const GET_QUERY_FILTER: usize = 0xb0;
}
/// `PxBase::mConcreteType`: what kind of object this is.
const CONCRETE_TYPE: usize = 0x08;

const NEVER_MOVES: u16 = 1 << 0;
const CAN_MOVE: u16 = 1 << 1;
const PRE_FILTER: u16 = 1 << 2;

/// `PxQueryFilterData`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Query {
    /// ARK's `word0` is 0 for an object search, and then `word1` is the types it wants.
    words: [u32; 4],
    lists: u16,
    client: u8,
}

/// The same search over the moving list only, when no never-moving object has a type it wants.
fn narrowed(q: &Query, fixed_types: u32) -> Option<Query> {
    let by_type = q.words[0] == 0 && q.words[1] != 0;
    let both = NEVER_MOVES | CAN_MOVE | PRE_FILTER;
    (by_type && q.lists & both == both && q.words[1] & fixed_types == 0).then_some(Query { lists: q.lists & !NEVER_MOVES, ..*q })
}

/// The type a shape was given: ARK keeps the channel in the top byte of `word3`.
fn type_bit(words: &[u32; 4]) -> u32 {
    1 << (words[3] >> 24 & 31)
}

/// Types seen on never-moving objects, one bit each. Bits are only ever added.
static FIXED_TYPES: AtomicU32 = AtomicU32::new(0);
/// The `mConcreteType` of a never-moving object, read from the ones PhysX lists as such.
static FIXED_KIND: AtomicU16 = AtomicU16::new(0);
static READY: AtomicBool = AtomicBool::new(false);
static GAVE_UP: AtomicBool = AtomicBool::new(false);
static CENSUS_WORLD: AtomicUsize = AtomicUsize::new(0);
static TICKS: AtomicU32 = AtomicU32::new(0);

static WORLD: AtomicUsize = AtomicUsize::new(0);
static SCENE_FN: AtomicUsize = AtomicUsize::new(0);
static PRE_FILTER_FN: AtomicUsize = AtomicUsize::new(0);
static RAYCAST: AtomicUsize = AtomicUsize::new(0);
static SWEEP: AtomicUsize = AtomicUsize::new(0);
static OVERLAP: AtomicUsize = AtomicUsize::new(0);
static SET_FILTER: AtomicUsize = AtomicUsize::new(0);

type SceneFn = unsafe extern "system" fn(i32) -> usize;
type LockFn = unsafe extern "system" fn(usize, usize, u32);
type UnlockFn = unsafe extern "system" fn(usize);
type RaycastFn = unsafe extern "system" fn(usize, usize, usize, f32, usize, usize, *const Query, usize, usize) -> u8;
type SweepFn = unsafe extern "system" fn(usize, usize, usize, usize, f32, usize, usize, *const Query, usize, usize, f32) -> u8;
type OverlapFn = unsafe extern "system" fn(usize, usize, usize, usize, *const Query, usize) -> u8;
type PreFilterFn = unsafe extern "system" fn(usize, usize, usize, usize, usize) -> i32;
type PostFilterFn = unsafe extern "system" fn(usize, usize, usize) -> i32;
type SetFilterFn = unsafe extern "system" fn(usize, *const [u32; 4]);
/// `getActor()` takes nothing. The spare argument is a scratch buffer, so a wrong slot that fills one in writes there.
type GetActorFn = unsafe extern "system" fn(usize, *mut [u64; 16]) -> usize;
type GetFilterFn = unsafe extern "system" fn(usize, *mut [u32; 4]) -> usize;

type Object = GamePtr<u8, DefaultUserAddr>;

/// The object's method at this vtable offset; `F` must be its signature.
fn slot<F: Copy>(object: usize, offset: usize) -> Option<F> {
    Object::new(object)?.vcall(offset)
}

fn field<T: Copy>(object: usize, offset: usize) -> Option<T> {
    Object::new(object)?.read_at(offset)
}

fn never_moves(owner: usize) -> bool {
    field::<u16>(owner, CONCRETE_TYPE) == Some(FIXED_KIND.load(Relaxed))
}

fn owner_of(shape: usize) -> Option<usize> {
    let mut scratch = [0u64; 16];
    // SAFETY: a live `PxShape` calling its own method, which takes nothing (see `GetActorFn`).
    Some(unsafe { slot::<GetActorFn>(shape, shape::GET_ACTOR)?(shape, &mut scratch) })
}

/// One of our own objects, handed back by PhysX as the address we gave it.
unsafe fn mine<'a, T>(this: usize) -> Option<&'a T> {
    GamePtr::<T, DefaultUserAddr>::new(this).map(|p| unsafe { &*p.as_ptr() })
}

/// The narrowed search, when this is one of ARK's own searches (its own filter) and the switch is on.
unsafe fn narrow(q: *const Query, filter: usize) -> Option<Query> {
    if filter == 0 || !READY.load(Acquire) || !opt_registry::is_enabled(ids::CPUFIX_SEARCH_LISTS) {
        return None;
    }
    let ours = slot::<usize>(filter, 0) == Some(PRE_FILTER_FN.load(Relaxed));
    ours.then(|| narrowed(unsafe { &*q }, FIXED_TYPES.load(Acquire)))?
}

unsafe extern "system" fn raycast(s: usize, from: usize, dir: usize, far: f32, hits: usize, want: usize, q: *const Query, filter: usize, cache: usize) -> u8 {
    let stock: RaycastFn = unsafe { transmute_addr(RAYCAST.load(Relaxed)) };
    unsafe { search(0, q, filter, |q, filter| stock(s, from, dir, far, hits, want, q, filter, cache)) }
}

unsafe extern "system" fn sweep(s: usize, what: usize, at: usize, dir: usize, far: f32, hits: usize, want: usize, q: *const Query, filter: usize, cache: usize, grow: f32) -> u8 {
    let stock: SweepFn = unsafe { transmute_addr(SWEEP.load(Relaxed)) };
    unsafe { search(1, q, filter, |q, filter| stock(s, what, at, dir, far, hits, want, q, filter, cache, grow)) }
}

unsafe extern "system" fn overlap(s: usize, what: usize, at: usize, hits: usize, q: *const Query, filter: usize) -> u8 {
    let stock: OverlapFn = unsafe { transmute_addr(OVERLAP.load(Relaxed)) };
    unsafe { search(2, q, filter, |q, filter| stock(s, what, at, hits, q, filter)) }
}

#[inline]
unsafe fn search(kind: usize, q: *const Query, filter: usize, run: impl Fn(*const Query, usize) -> u8) -> u8 {
    let Some(less) = (unsafe { narrow(q, filter) }) else { return run(q, filter) };
    if checking() { check::search(kind, q, &less, filter, run) } else { run(&less, filter) }
}

unsafe extern "system" fn set_query_filter(shape: usize, words: *const [u32; 4]) {
    let bit = type_bit(unsafe { &*words });
    if FIXED_TYPES.load(Relaxed) & bit == 0 {
        // A shape without an owner yet counts as never moving: that only ever costs speed.
        if owner_of(shape).is_none_or(|owner| owner == 0 || never_moves(owner)) {
            // Known before the shape has the type, so no search can miss it.
            FIXED_TYPES.fetch_or(bit, AcqRel);
        }
    }
    let stock: SetFilterFn = unsafe { transmute_addr(SET_FILTER.load(Relaxed)) };
    unsafe { stock(shape, words) }
}

/// What one walk over a list found.
#[derive(Default)]
struct Census {
    shapes: u32,
    types: u32,
    shape_vtable: usize,
    kind: Option<u16>,
    /// Some shape had another vtable or kind of owner, or `getActor` did not name its owner.
    odd: bool,
}

#[repr(C)]
struct CensusFilter {
    vtable: *const [usize; 3],
    found: std::cell::RefCell<Census>,
}

unsafe extern "system" fn census_shape(this: usize, _q: usize, shape: usize, owner: usize, _want: usize) -> i32 {
    let Some(filter) = (unsafe { mine::<CensusFilter>(this) }) else { return 0 };
    let mut c = filter.found.borrow_mut();
    let mut words = [0u32; 4];
    match slot::<GetFilterFn>(shape, shape::GET_QUERY_FILTER) {
        Some(get) => _ = unsafe { get(shape, &mut words) },
        None => c.odd = true,
    }
    let (vtable, kind) = (field(shape, 0).unwrap_or(0), field(owner, CONCRETE_TYPE));
    c.odd |= (c.shapes > 0 && (c.shape_vtable != vtable || c.kind != kind)) || kind.is_none() || owner_of(shape) != Some(owner);
    (c.shape_vtable, c.kind) = (vtable, kind);
    c.shapes += 1;
    c.types |= type_bit(&words);
    0 // not a hit: PhysX moves on without testing the shape itself
}

unsafe extern "system" fn no_hit(_: usize, _: usize, _: usize) -> i32 {
    0
}
unsafe extern "system" fn nothing(_: usize, _: u32) -> usize {
    0
}

/// Visits every object in one list: an overlap with a ball bigger than the map, whose filter looks and says no.
unsafe fn census(s: usize, list: u16) -> Census {
    let vtable = [fn_addr(census_shape as PreFilterFn), fn_addr(no_hit as PostFilterFn), fn_addr(nothing as unsafe extern "system" fn(usize, u32) -> usize)];
    let filter = CensusFilter { vtable: &vtable, found: Default::default() };
    // `PxHitCallback`: vtable, one blocking hit, whether there is one, and an empty list of touches. None is ever used.
    let mut hits = [0u64; 32];
    let hit_vtable = [fn_addr(nothing as unsafe extern "system" fn(usize, u32) -> usize); 3];
    hits[0] = hit_vtable.as_ptr() as u64;
    let at: [f32; 7] = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
    let q = Query { words: [0; 4], lists: list | PRE_FILTER, client: 0 };
    let ball = [0, 1.0e8f32.to_bits()]; // `PxSphereGeometry`: its type, its radius
    let (Some(lock), Some(overlap), Some(unlock)) = (slot::<LockFn>(s, scene::LOCK_READ), slot::<OverlapFn>(s, scene::OVERLAP), slot::<UnlockFn>(s, scene::UNLOCK_READ)) else {
        return Census { odd: true, ..Default::default() };
    };
    // SAFETY: a live scene, locked for reading; everything passed outlives the call.
    unsafe {
        lock(s, 0, 0);
        overlap(s, ball.as_ptr() as usize, at.as_ptr() as usize, hits.as_mut_ptr() as usize, &q, std::ptr::from_ref(&filter) as usize);
        unlock(s);
    }
    filter.found.into_inner()
}

fn scenes(world: usize) -> Vec<usize> {
    let physics = field::<usize>(world, WORLD_PHYSICS).unwrap_or(0);
    let count = field::<u32>(physics, PHYSICS_COUNT).unwrap_or(0).min(3) as usize;
    let scene: SceneFn = unsafe { transmute_addr(SCENE_FN.load(Relaxed)) };
    (0..count).filter_map(|i| field::<i32>(physics, PHYSICS_INDEX + i * 4)).map(|i| unsafe { scene(i) }).filter(|s| *s != 0).collect()
}

/// Once a frame on the game thread. Does nothing until the switch is first on. Then attaches as soon as a world has something that never moves, then only looks again
/// when the world is a new one.
pub(crate) fn on_game_tick() {
    let at = WORLD.load(Relaxed);
    if at == 0 || GAVE_UP.load(Relaxed) || !opt_registry::is_enabled(ids::CPUFIX_SEARCH_LISTS) {
        return;
    }
    let world = field::<usize>(at, 0).filter(|w| Object::new(*w).is_some()).unwrap_or(0);
    if world == 0 || world == CENSUS_WORLD.load(Relaxed) || TICKS.fetch_add(1, Relaxed) % 30 != 0 {
        if checking() {
            check::report();
        }
        return;
    }
    let began = Instant::now();
    let all = scenes(world);
    let fixed: Vec<Census> = all.iter().map(|s| unsafe { census(*s, NEVER_MOVES) }).collect();
    let Some(first) = fixed.iter().find(|c| c.shapes > 0) else { return };
    if fixed.iter().any(|c| c.odd || (c.shapes > 0 && (c.kind != first.kind || c.shape_vtable != first.shape_vtable))) {
        return give_up("PhysX is not laid out as expected");
    }
    let kind = first.kind.unwrap_or(0);
    // The moving list must be another kind, or the two could not be told apart.
    if all.iter().any(|s| { let c = unsafe { census(*s, CAN_MOVE) }; c.shapes > 0 && c.kind == Some(kind) }) {
        return give_up("moving and fixed objects look the same");
    }
    if !READY.load(Acquire) {
        FIXED_KIND.store(kind, Release);
        if let Err(e) = unsafe { attach(first.shape_vtable, field(all[0], 0).unwrap_or(0)) } {
            return give_up(e);
        }
        // Again now that new types are being watched, for any set between the first look and the hook.
        for s in &all {
            FIXED_TYPES.fetch_or(unsafe { census(*s, NEVER_MOVES) }.types, AcqRel);
        }
    }
    FIXED_TYPES.fetch_or(fixed.iter().fold(0, |t, c| t | c.types), AcqRel);
    CENSUS_WORLD.store(world, Relaxed);
    READY.store(true, Release);
    let shapes: u32 = fixed.iter().map(|c| c.shapes).sum();
    crate::log(&format!("cpufix: search lists ready ({shapes} fixed shapes, types {:#010x}, {:.1} ms)", FIXED_TYPES.load(Relaxed), began.elapsed().as_secs_f64() * 1e3));
}

fn give_up(why: &str) {
    GAVE_UP.store(true, Relaxed);
    READY.store(false, Release);
    crate::log(&format!("cpufix: search lists off ({why})"));
}

unsafe fn attach(shape_vtable: usize, scene_vtable: usize) -> Result<(), &'static str> {
    unsafe {
        crate::host::hook_vtable_slot(shape_vtable, shape::SET_QUERY_FILTER / 8, fn_addr(set_query_filter as SetFilterFn), &SET_FILTER)?;
        crate::host::hook_vtable_slot(scene_vtable, scene::RAYCAST / 8, fn_addr(raycast as RaycastFn), &RAYCAST)?;
        crate::host::hook_vtable_slot(scene_vtable, scene::SWEEP / 8, fn_addr(sweep as SweepFn), &SWEEP)?;
        crate::host::hook_vtable_slot(scene_vtable, scene::OVERLAP / 8, fn_addr(overlap as OverlapFn), &OVERLAP)
    }
}

pub(super) fn install(at: &dyn Fn(&str) -> Option<usize>) {
    let (Some(world), Some(scene), Some(pre)) = (at(SYM_WORLD), at(SYM_SCENE), at(SYM_PRE_FILTER)) else {
        crate::log("cpufix: search lists skipped (symbol missing)");
        return;
    };
    SCENE_FN.store(scene, Relaxed);
    PRE_FILTER_FN.store(pre, Relaxed);
    WORLD.store(world, Relaxed);
}

fn checking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARK_SEARCH_CHECK").is_ok_and(|v| v == "1"))
}

/// `ARK_SEARCH_CHECK=1`: the proof and both times, in the real game.
mod check {
    use super::*;

    #[derive(Default)]
    struct Row {
        ns: [AtomicU64; 2],
        runs: [AtomicU64; 2],
        /// Shapes the filter was asked about in the never-moving list, and those it let through. The second must stay 0.
        fixed_seen: AtomicU64,
        fixed_hit: AtomicU64,
        moving_hit: AtomicU64,
        counted: AtomicU64,
    }
    static ROWS: [Row; 3] = [const { Row { ns: [const { AtomicU64::new(0) }; 2], runs: [const { AtomicU64::new(0) }; 2], fixed_seen: AtomicU64::new(0), fixed_hit: AtomicU64::new(0), moving_hit: AtomicU64::new(0), counted: AtomicU64::new(0) } }; 3];

    #[repr(C)]
    struct Counting {
        vtable: *const [usize; 3],
        inner: usize,
        fixed_seen: Cell<u64>,
        fixed_hit: Cell<u64>,
        moving_hit: Cell<u64>,
    }

    unsafe extern "system" fn pre(this: usize, q: usize, shape: usize, owner: usize, want: usize) -> i32 {
        let Some(c) = (unsafe { mine::<Counting>(this) }) else { return 0 };
        // `narrow` only lets ARK's own filter through, so this is its method.
        let stock: PreFilterFn = unsafe { transmute_addr(PRE_FILTER_FN.load(Relaxed)) };
        let hit = unsafe { stock(c.inner, q, shape, owner, want) };
        let fixed = never_moves(owner);
        c.fixed_seen.set(c.fixed_seen.get() + fixed as u64);
        c.fixed_hit.set(c.fixed_hit.get() + (fixed && hit != 0) as u64);
        c.moving_hit.set(c.moving_hit.get() + (!fixed && hit != 0) as u64);
        hit
    }
    unsafe extern "system" fn post(this: usize, q: usize, hit: usize) -> i32 {
        let Some(c) = (unsafe { mine::<Counting>(this) }) else { return 0 };
        slot::<PostFilterFn>(c.inner, 8).map_or(0, |stock| unsafe { stock(c.inner, q, hit) })
    }

    pub fn search(kind: usize, q: *const Query, less: &Query, filter: usize, run: impl Fn(*const Query, usize) -> u8) -> u8 {
        thread_local!(static TURN: Cell<usize> = const { Cell::new(0) });
        let (turn, row) = (TURN.replace(TURN.get().wrapping_add(1)) % 3, &ROWS[kind]);
        if turn == 2 {
            let vtable = [fn_addr(pre as PreFilterFn), fn_addr(post as PostFilterFn), fn_addr(nothing as unsafe extern "system" fn(usize, u32) -> usize)];
            let c = Counting { vtable: &vtable, inner: filter, fixed_seen: Cell::new(0), fixed_hit: Cell::new(0), moving_hit: Cell::new(0) };
            let found = run(q, std::ptr::from_ref(&c) as usize);
            row.counted.fetch_add(1, Relaxed);
            row.fixed_seen.fetch_add(c.fixed_seen.get(), Relaxed);
            row.fixed_hit.fetch_add(c.fixed_hit.get(), Relaxed);
            row.moving_hit.fetch_add(c.moving_hit.get(), Relaxed);
            return found;
        }
        let began = Instant::now();
        let found = run(if turn == 0 { q } else { less }, filter);
        row.ns[turn].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        row.runs[turn].fetch_add(1, Relaxed);
        found
    }

    pub fn report() {
        static FRAMES: AtomicU64 = AtomicU64::new(0);
        if FRAMES.fetch_add(1, Relaxed) % 1000 != 999 {
            return;
        }
        for (name, r) in ["ray", "sweep", "overlap"].iter().zip(&ROWS) {
            let us = |i: usize| r.ns[i].load(Relaxed) as f64 / 1e3 / r.runs[i].load(Relaxed).max(1) as f64;
            let searches: u64 = r.runs[0].load(Relaxed) + r.runs[1].load(Relaxed) + r.counted.load(Relaxed);
            crate::log(&format!(
                "cpufix: search check {name}: {searches} searches, {:.1} us stock, {:.1} us narrowed; in {} counted: {} fixed shapes visited, {} let through (must be 0), {} creatures",
                us(0), us(1), r.counted.load(Relaxed), r.fixed_seen.load(Relaxed), r.fixed_hit.load(Relaxed), r.moving_hit.load(Relaxed)
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: u32 = 1 << 11;
    const DINO: u32 = 1 << 12;
    const STRUCTURE: u32 = 1 << 17;
    const STOCK: Query = Query { words: [0, PLAYER | DINO | 1 << 29, 0, 0x0100_0001], lists: 0xf, client: 0 };

    #[test]
    fn only_a_search_for_types_that_never_stand_still_is_narrowed() {
        // The name-tag sweep over a world of ground and buildings: the moving list, and nothing else changed.
        assert_eq!(narrowed(&STOCK, 1 | STRUCTURE), Some(Query { lists: 0xe, ..STOCK }));
        // One statue of a wanted type, and the search is stock again.
        assert_eq!(narrowed(&STOCK, 1 | DINO), None);
        // A search that also wants buildings.
        assert_eq!(narrowed(&Query { words: [0, PLAYER | STRUCTURE, 0, 1], ..STOCK }, 1 | STRUCTURE), None);
        // By channel (`word0` 1), a hit can block others: never touched.
        assert_eq!(narrowed(&Query { words: [1, PLAYER, DINO, 1], ..STOCK }, 1), None);
        // Without ARK's filter, or already one list.
        assert_eq!(narrowed(&Query { lists: 0x3, ..STOCK }, 1), None);
        assert_eq!(narrowed(&Query { lists: 0xd, ..STOCK }, 1), None);
    }

    #[test]
    fn a_shapes_type_is_the_top_byte_ark_wrote() {
        assert_eq!(type_bit(&[7, 0, 0, 12 << 24 | 0x31]), DINO);
        assert_eq!(std::mem::offset_of!(Query, lists), 16);
    }
}
