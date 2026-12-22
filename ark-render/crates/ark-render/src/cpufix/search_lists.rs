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
//! The search for a mate (`APrimalDinoCharacter::UpdateMateBoost`, every frame for every tame with a name tag) wants one
//! yes or no, but turns every creature in reach into a result first. While it runs, creatures its own test would turn down
//! (another species or team, the same sex, a baby, itself) are dropped before that. ARK's test still decides on the rest.
//!
//! `ARK_SEARCH_CHECK=1` proves it in the real game: it runs searches in turn as stock, narrowed, and as stock while
//! counting never-moving objects the filter let through (must stay 0). Every mate search runs both ways and the answers are
//! compared. It logs the counts and both times.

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
const SYM_MATE: &str = "?UpdateMateBoost@APrimalDinoCharacter@@QEAAXXZ";
/// mov [rsp+8],rcx; push rsi; push rdi; sub rsp,168h
const PROLOGUE_MATE: &[u8] = &[0x48, 0x89, 0x4c, 0x24, 0x08, 0x56, 0x57, 0x48, 0x81, 0xec, 0x68, 0x01, 0x00, 0x00];
/// The types it asks for (0073362c).
const MATE_TYPES: u32 = 0x2000_1000;
/// What its test reads (0073329e to 00733807, client PDB). `FEMALE` and `BABY` are valid only on a creature.
mod dino {
    pub const CLASS: usize = 0x10;
    pub const TEAM: usize = 0x218;
    pub const FEMALE: (usize, u32) = (0x14e4, 1 << 21);
    pub const MATE_BOOST: (usize, u32) = (0x14f0, 1 << 18);
    pub const BABY: (usize, u32) = (0x1500, 1 << 6);
}
/// From a PhysX object to its actor, as `ConvertQueryOverlap` goes: user data (type 1 is a body), the body's component
/// (a weak pointer), the component's owner once it is cached.
mod body {
    pub const USER_DATA: usize = 0x10;
    pub const COMPONENT: usize = 0x138;
    pub const OWNER_KNOWN: usize = 0xb8;
    pub const OWNER: usize = 0xc0;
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
type MateFn = unsafe extern "system" fn(usize);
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
    if let Some(for_mate) = MATE.take().filter(|_| unsafe { &*q }.words[1] == MATE_TYPES && slot::<usize>(filter, 0) == Some(PRE_FILTER_FN.load(Relaxed))) {
        let Some(me) = for_mate.me else { return unsafe { stock(s, what, at, hits, q, filter) } };
        let vtable = [fn_addr(mate_pre as PreFilterFn), fn_addr(mate_post as PostFilterFn), fn_addr(nothing as unsafe extern "system" fn(usize, u32) -> usize)];
        let mates = MateFilter { vtable: &vtable, inner: filter, me };
        let less = unsafe { narrow(q, filter) };
        return unsafe { stock(s, what, at, hits, less.as_ref().map_or(q, std::ptr::from_ref), std::ptr::from_ref(&mates) as usize) };
    }
    unsafe { search(2, q, filter, |q, filter| stock(s, what, at, hits, q, filter)) }
}

#[inline]
unsafe fn search(kind: usize, q: *const Query, filter: usize, run: impl Fn(*const Query, usize) -> u8) -> u8 {
    let Some(less) = (unsafe { narrow(q, filter) }) else { return run(q, filter) };
    if checking() { check::search(kind, q, &less, filter, run) } else { run(&less, filter) }
}

/// What the mate test compares.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Creature {
    at: usize,
    class: usize,
    team: i32,
    female: bool,
    baby: bool,
}

impl Creature {
    fn read(at: usize) -> Option<Self> {
        let bit = |(offset, bit): (usize, u32)| Some(field::<u32>(at, offset)? & bit != 0);
        Some(Self { at, class: field(at, dino::CLASS)?, team: field(at, dino::TEAM)?, female: bit(dino::FEMALE)?, baby: bit(dino::BABY)? })
    }

    /// ARK's own test, on two creatures of one species.
    fn could_mate(&self, other: &Self) -> bool {
        other.class == self.class && other.team == self.team && other.at != self.at && !other.baby && other.female != self.female
    }
}

/// Set just before a mate search and taken by the first overlap in it, so nothing the creature's own scripts look for
/// afterwards is ever filtered. Without `me` that overlap is left as it is (for the check).
#[derive(Clone, Copy)]
struct ForMate {
    me: Option<Creature>,
}
thread_local! {
    static MATE: Cell<Option<ForMate>> = const { Cell::new(None) };
}
static MATE_FN: AtomicUsize = AtomicUsize::new(0);
static OBJECTS: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct MateFilter {
    vtable: *const [usize; 3],
    inner: usize,
    me: Creature,
}

/// The actor a PhysX object belongs to, or none when any step is not the plain case.
fn actor_of(owner: usize) -> Option<usize> {
    let user = field::<usize>(owner, body::USER_DATA)?;
    if field::<u32>(user, 0)? != 1 {
        return None;
    }
    let [index, serial] = field::<[i32; 2]>(field(user, 8)?, body::COMPONENT)?;
    let all = OBJECTS.load(Relaxed);
    if serial == 0 || !(0..field::<i32>(all, 0x24)?).contains(&index) {
        return None;
    }
    let chunk = field::<usize>(field(all, 0x10)?, (index as usize >> 16) * 8)?;
    let item = (index as usize & 0xffff) * 16;
    let component = (field::<i32>(chunk, item + 8)? == serial).then(|| field::<usize>(chunk, item))??;
    (field::<u32>(component, body::OWNER_KNOWN)? & 1 != 0).then(|| field(component, body::OWNER))?.filter(|a| *a != 0)
}

/// True only when ARK's test is certain to turn this object down.
fn no_mate(me: &Creature, owner: usize) -> bool {
    let Some(actor) = actor_of(owner) else { return false };
    // The rest of the test may only be read from a creature, and one of my species is one.
    field::<usize>(actor, dino::CLASS).is_some_and(|class| class != me.class) || Creature::read(actor).is_some_and(|it| !me.could_mate(&it))
}

unsafe extern "system" fn mate_pre(this: usize, q: usize, shape: usize, owner: usize, want: usize) -> i32 {
    let Some(f) = (unsafe { mine::<MateFilter>(this) }) else { return 0 };
    if no_mate(&f.me, owner) {
        return 0;
    }
    // Only set around ARK's own filter, so this is its method.
    let stock: PreFilterFn = unsafe { transmute_addr(PRE_FILTER_FN.load(Relaxed)) };
    unsafe { stock(f.inner, q, shape, owner, want) }
}

unsafe extern "system" fn mate_post(this: usize, q: usize, hit: usize) -> i32 {
    let Some(f) = (unsafe { mine::<MateFilter>(this) }) else { return 0 };
    slot::<PostFilterFn>(f.inner, 8).map_or(0, |stock| unsafe { stock(f.inner, q, hit) })
}

unsafe extern "system" fn update_mate_boost(me: usize) {
    let stock: MateFn = unsafe { transmute_addr(MATE_FN.load(Relaxed)) };
    let search = |me: Option<Creature>, at: usize| {
        let before = MATE.replace(Some(ForMate { me }));
        // SAFETY: the engine's own call.
        unsafe { stock(at) };
        MATE.set(before);
    };
    match Creature::read(me).filter(|_| READY.load(Acquire) && opt_registry::is_enabled(ids::CPUFIX_SEARCH_LISTS)) {
        None => unsafe { stock(me) },
        Some(it) if checking() => check::mate(me, |mine| search(mine.then_some(it), me)),
        it => search(it, me),
    }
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
    let (Some(objects), Some(mate)) = (at(super::SYM_GUOBJECT_ARRAY), at(SYM_MATE)) else { return };
    OBJECTS.store(objects, Relaxed);
    // SAFETY: a whole-instruction prologue of a method that takes nothing. Does nothing of its own until `READY`.
    if let Err(why) = unsafe { crate::host::hook_detour(mate, PROLOGUE_MATE, fn_addr(update_mate_boost as MateFn), &MATE_FN) } {
        crate::log(&format!("cpufix: mate search left as it is ({why})"));
    }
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

    /// Mate searches, answers that differed (must be 0), mates found, and nanoseconds of ARK's way and ours.
    static MATES: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

    /// ARK's search, then ours. The second starts from the first one's answer, so a creature hears of a change only once.
    pub fn mate(me: usize, search: impl Fn(bool)) {
        let answer = || field::<u32>(me, dino::MATE_BOOST.0).map(|v| v & dino::MATE_BOOST.1 != 0);
        let timed = |mine: bool, i: usize| {
            let began = Instant::now();
            search(mine);
            MATES[i].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            answer()
        };
        // Whichever goes second finds the memory warm, so they take turns.
        let first = MATES[0].fetch_add(1, Relaxed) % 2 == 0;
        let (a, b) = (timed(!first, 3 + !first as usize), timed(first, 3 + first as usize));
        MATES[1].fetch_add((a != b) as u64, Relaxed);
        MATES[2].fetch_add((a == Some(true)) as u64, Relaxed);
    }

    pub fn report() {
        static FRAMES: AtomicU64 = AtomicU64::new(0);
        if FRAMES.fetch_add(1, Relaxed) % 1000 != 999 {
            return;
        }
        let [n, wrong, found, ark, ours] = [0, 1, 2, 3, 4].map(|i: usize| MATES[i].load(Relaxed));
        if n > 0 {
            let us = |ns: u64| ns as f64 / 1e3 / n as f64;
            crate::log(&format!("cpufix: search check mate: {n} searches, {found} found one, {wrong} answers differ (must be 0); {:.1} us ARK's way, {:.1} us ours", us(ark), us(ours)));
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
    fn only_a_grown_teammate_of_the_same_species_and_the_other_sex_is_a_mate() {
        let me = Creature { at: 1, class: 7, team: 3, female: true, baby: false };
        let mate = Creature { at: 2, female: false, ..me };
        assert!(me.could_mate(&mate) && mate.could_mate(&me));
        for no in [me, Creature { at: 2, ..me }, Creature { class: 8, ..mate }, Creature { team: 4, ..mate }, Creature { baby: true, ..mate }] {
            assert!(!me.could_mate(&no), "{no:?}");
        }
    }

    /// A PhysX object, its body, component, owner and the object table, laid out as in the game.
    #[test]
    fn an_object_is_dropped_only_when_its_owner_is_known_and_no_mate() {
        let block = |n: usize| Box::leak(vec![0u64; n / 8].into_boxed_slice());
        let at = |b: &[u64]| b.as_ptr().expose_provenance();
        let creature = |class: u64, female: bool| {
            let c = block(0x1600);
            c[dino::CLASS / 8] = class;
            c[dino::TEAM / 8] = 3;
            c[0x14e0 / 8] = if female { (dino::FEMALE.1 as u64) << 32 } else { 0 };
            at(c)
        };
        let me = Creature::read(creature(7, true)).unwrap();
        assert!(me.female && !me.baby && me.team == 3);
        let (all, chunks, items) = (block(0x40), block(8), block(64));
        (all[2], all[4], chunks[0]) = (at(chunks) as u64, 4u64 << 32, at(items) as u64);
        let object = |actor: usize, known: u64, serial: u64| {
            let (o, user, b, c) = (block(0x18), block(16), block(0x140), block(0xc8));
            (o[2], user[0], user[1], b[0x138 / 8]) = (at(user) as u64, 1, at(b) as u64, 2 | serial << 32);
            (c[0xb8 / 8], c[0xc0 / 8]) = (known, actor as u64);
            (at(o), at(c) as u64)
        };
        OBJECTS.store(at(all), Relaxed);
        let mut dropped = |actor: usize, known: u64, serial: u64| {
            let (o, component) = object(actor, known, serial);
            (items[4], items[5]) = (component, 9);
            no_mate(&me, o)
        };
        assert!(!dropped(creature(7, false), 1, 9), "a mate stays");
        assert!(dropped(creature(7, true), 1, 9) && dropped(creature(8, false), 1, 9) && dropped(me.at, 1, 9));
        // Owner not cached yet, or the component gone: ARK's own code decides.
        assert!(!dropped(creature(8, false), 0, 9) && !dropped(creature(8, false), 1, 5));
    }

    #[test]
    fn a_shapes_type_is_the_top_byte_ark_wrote() {
        assert_eq!(type_bit(&[7, 0, 0, 12 << 24 | 0x31]), DINO);
        assert_eq!(std::mem::offset_of!(Query, lists), 16);
    }
}
