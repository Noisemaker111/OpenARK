//! Deciding what falls in each shadow, four shadows at a time.
//!
//! Every frame the drawing thread walks the scene's tree of objects and asks, for each object and each of the sun's shadow
//! maps in turn, whether it can throw a shadow there (`FSceneRenderer::GatherShadowPrimitives`). The answer is nearly
//! always no: too far to the side, behind the light, outside the map's box, or too small to see. Those four tests need only
//! the bounds the tree keeps with each object, but ARK goes to the object itself first, repeats everything for each map, and
//! waits for memory at every step. Here the walk is ARK's, in the same order, but it asks for memory ahead of time and runs
//! those four tests first, on four maps at once. ARK's own code then gets the objects and maps that are left. The sums are
//! ARK's own, in its order and precision, so a map is left out exactly when ARK would have said no.
//!
//! `ARK_SHADOW_CHECK=1` proves it in the real game: ARK's own walk must meet the same objects in the same order, and ARK also
//! runs over every map that was left out and may not add the object to any. It logs the counts and the time of both ways.

use std::arch::x86_64::*;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use game_toolkit::call::{fn_addr, transmute_addr};
use game_toolkit::ptr::{DefaultUserAddr, GamePtr};

use crate::opt_registry::{self, ids};

const SYM_GATHER: &str = "?GatherShadowPrimitives@FSceneRenderer@@IEAAXAEBV?$TArray@PEAVFProjectedShadowInfo@@VSceneRenderingAllocator@@@@0_N@Z";
/// mov [rsp+20h],r9b; mov [rsp+18h],r8; mov [rsp+10h],rdx
const PROLOGUE_GATHER: &[u8] = &[0x44, 0x88, 0x4c, 0x24, 0x20, 0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x54, 0x24, 0x10];
const SYM_ONE: &str = "?GatherShadowsForPrimitiveInner@FSceneRenderer@@IEAAXAEBVFPrimitiveSceneInfoCompact@@AEBV?$TArray@PEAVFProjectedShadowInfo@@VSceneRenderingAllocator@@@@1_N@Z";
/// mov rax,rsp; mov [rax+20h],r9; mov [rax+8],rcx; push rbx; push r12; push r13
const PROLOGUE_ONE: &[u8] = &[0x48, 0x8b, 0xc4, 0x4c, 0x89, 0x48, 0x20, 0x48, 0x89, 0x48, 0x08, 0x53, 0x41, 0x54, 0x41, 0x55];
const SYM_ADD: &str = "?AddSubjectPrimitive@FProjectedShadowInfo@@QEAAXPEAVFPrimitiveSceneInfo@@PEAV?$TArray@VFViewInfo@@V?$TSizedDefaultAllocator@$0CA@@@@@@Z";
/// push rbp; push rbx; push rsi; push rdi; push r14; lea rbp,[rsp-80h]; sub rsp,180h
const PROLOGUE_ADD: &[u8] = &[0x40, 0x55, 0x53, 0x56, 0x57, 0x41, 0x56, 0x48, 0x8d, 0x6c, 0x24, 0x80, 0x48, 0x81, 0xec, 0x80, 0x01, 0x00, 0x00];
/// In `GatherShadowsForPrimitiveInner`, the three `mov rcx,[rip+..]` that load the "too small to see" settings: for a
/// reflective map, for one traced through distance fields, and for any other.
const LOADS_SETTING: [usize; 3] = [0x3cb, 0x3d4, 0x3e1];

/// `FPrimitiveSceneInfoCompact`
mod object {
    /// Centre, half size and radius.
    pub const BOUNDS: usize = 0x10;
    pub const FLAGS: usize = 0x3c;
    pub const CASTS: u32 = 2;
}
/// `FSceneRenderer::Scene`, and in `FScene` the number of static meshes and the tree of objects.
const SCENE: usize = 0x8;
const MESH_COUNT: usize = 0x1bd8;
const TREE: usize = 0x21f0;
/// The tree's root node is its first field; the space it covers follows.
mod tree {
    pub const CENTRE: usize = 0x480;
    pub const CHILD_SIZE: usize = 0x4a0;
    pub const SIZE: usize = 0x4c0;
}
/// `TOctree::FNode`: 16 objects inline or more elsewhere.
mod node {
    pub const MORE: usize = 0x400;
    pub const COUNT: usize = 0x408;
    pub const CHILDREN: usize = 0x438;
    pub const BELOW: usize = 0x478;
}
/// `FPrimitiveSceneInfo::StaticMeshes`
const MESHES: usize = 0x60;
/// `FProjectedShadowInfo`
mod shadow {
    pub const LIGHT: usize = 0x10;
    pub const VIEW: usize = 0x68;
    pub const SHIFT: usize = 0x74;
    /// `CasterFrustum.PermutedPlanes`
    pub const CASTERS: usize = 0x210;
    pub const MIN_Z: usize = 0x3d0;
    /// Centre and radius.
    pub const BOUNDS: usize = 0x3d4;
    /// `CascadeSettings.ShadowBoundsAccurate.PermutedPlanes`
    pub const PLANES: usize = 0x490;
    pub const FLAGS: usize = 0x594;
    pub const REFLECTIVE: u32 = 1 << 8;
    pub const TRACED: u32 = 1 << 11;
    pub const CACHED: u32 = 1 << 12;
}
/// In a list of planes, after the inline ones: where more are, and their number.
const MORE_PLANES: usize = 0x80;
const PLANE_COUNT: usize = 0x90;
/// `FLightSceneInfo::Proxy`, and the light's direction: the first column of `FLightSceneProxy::WorldToLight`.
const LIGHT_PROXY: usize = 0x30;
const LIGHT_AXIS: [usize; 3] = [0x20, 0x30, 0x40];
/// The view's origin in `FViewInfo`.
const VIEW_ORIGIN: usize = 0x300;

const MOST: usize = 16;
const MOST_PLANES: usize = 16;

type GatherFn = unsafe extern "system" fn(usize, usize, usize, u8);
type OneFn = unsafe extern "system" fn(usize, usize, usize, usize, u8);
type AddFn = unsafe extern "system" fn(usize, usize, usize);

static GATHER: AtomicUsize = AtomicUsize::new(0);
static ONE: AtomicUsize = AtomicUsize::new(0);
static ADD: AtomicUsize = AtomicUsize::new(0);
/// Where each of [`LOADS_SETTING`] finds its setting.
static SETTINGS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
/// `TArray` as ARK reads it.
#[repr(C)]
struct List {
    data: *const usize,
    count: i32,
    room: i32,
}

fn field<T: Copy>(object: usize, offset: usize) -> Option<T> {
    GamePtr::<u8, DefaultUserAddr>::new(object)?.read_at(offset)
}

/// Four shadow maps side by side.
#[derive(Clone, Copy)]
struct Four {
    centre: [__m128; 3],
    radius: __m128,
    axis: [__m128; 3],
    /// Minus `MinPreSubjectZ`.
    front: __m128,
    eye: [__m128; 3],
    /// The square of the smallest visible size, 0 where ARK must decide.
    small: __m128,
}

/// The planes around one shadow map, in fours: X, Y, Z and W.
#[derive(Clone, Copy)]
struct Box_ {
    planes: [[__m128; 4]; MOST_PLANES / 4],
    fours: usize,
}

struct Shadows {
    fours: [Four; MOST / 4],
    boxes: [Box_; MOST],
    /// What each map asks of a whole branch of the tree, and its own shift of the world.
    casters: [(Box_, [f32; 3]); MOST],
    which: [usize; MOST],
    count: usize,
}

/// One map's numbers, before they are laid side by side.
#[derive(Clone, Copy, Default)]
struct One {
    centre: [f32; 3],
    radius: f32,
    axis: [f32; 3],
    front: f32,
    eye: [f32; 3],
    small: f32,
}

fn setting(which: usize) -> Option<f32> {
    // The value the drawing thread uses is the second one (`TConsoleVariableData::GetValueOnRenderThread`).
    field(field(SETTINGS[which].load(Relaxed), 0)?, 4)
}

const NO_PLANES: Box_ = Box_ { planes: [[unsafe { std::mem::zeroed() }; 4]; MOST_PLANES / 4], fours: 0 };

/// A `FConvexVolume::PermutedPlanes`; none when there are too many, as ARK then has to decide.
fn read_planes(at: usize) -> Option<Option<Box_>> {
    let mut planes = NO_PLANES;
    let count = usize::try_from(field::<i32>(at, PLANE_COUNT)?).ok()?;
    if count > MOST_PLANES {
        return Some(None);
    }
    planes.fours = count.div_ceil(4);
    let from = field::<usize>(at, MORE_PLANES)?;
    let from = if from == 0 { at } else { from };
    for (i, four) in planes.planes[..planes.fours].iter_mut().enumerate() {
        let raw = field::<[[f32; 4]; 4]>(from, i * 64)?;
        // SAFETY: SSE2 is part of the processor type this is built for; the arrays are four floats.
        *four = raw.map(|v| unsafe { _mm_loadu_ps(v.as_ptr()) });
    }
    Some(Some(planes))
}

fn read_one(at: usize) -> Option<(One, Box_, (Box_, [f32; 3]))> {
    let light = field::<usize>(field(at, shadow::LIGHT)?, LIGHT_PROXY)?;
    let [x, y, z, radius] = field::<[f32; 4]>(at, shadow::BOUNDS)?;
    let mut one = One { centre: [x, y, z], radius, front: -field::<f32>(at, shadow::MIN_Z)?, ..One::default() };
    for (to, offset) in one.axis.iter_mut().zip(LIGHT_AXIS) {
        *to = field(light, offset)?;
    }
    let (flags, view) = (field::<u32>(at, shadow::FLAGS)?, field::<usize>(at, shadow::VIEW)?);
    // A map kept from earlier frames has its own rule per object, so ARK decides about size there.
    if view != 0 && flags & shadow::CACHED == 0 {
        let least = setting(if flags & shadow::REFLECTIVE != 0 { 0 } else if flags & shadow::TRACED != 0 { 1 } else { 2 })?;
        (one.eye, one.small) = (field(view, VIEW_ORIGIN)?, least * least);
    }
    let casters = (read_planes(at + shadow::CASTERS)??, field(at, shadow::SHIFT)?);
    Some((one, read_planes(at + shadow::PLANES)?.unwrap_or(NO_PLANES), casters))
}

impl Shadows {
    fn read(list: usize) -> Option<Self> {
        let count = usize::try_from(field::<i32>(list, 8)?).ok().filter(|n| (1..=MOST).contains(n))?;
        let data = field::<usize>(list, 0)?;
        let (mut ones, mut which) = ([One::default(); MOST], [0; MOST]);
        let (mut boxes, mut casters) = ([NO_PLANES; MOST], [(NO_PLANES, [0.0; 3]); MOST]);
        for i in 0..count {
            which[i] = field(data, i * 8)?;
            (ones[i], boxes[i], casters[i]) = read_one(which[i])?;
        }
        Some(Self { casters, which, ..Self::of(&ones, boxes, count) })
    }

    fn of(ones: &[One; MOST], boxes: [Box_; MOST], count: usize) -> Self {
        let fours = std::array::from_fn(|f| {
            // SAFETY: as above.
            let lanes = |get: &dyn Fn(&One) -> f32| unsafe { _mm_loadu_ps(std::array::from_fn::<f32, 4, _>(|i| get(&ones[f * 4 + i])).as_ptr()) };
            let three = |get: &dyn Fn(&One) -> [f32; 3]| std::array::from_fn(|k| lanes(&|o| get(o)[k]));
            Four {
                centre: three(&|o| o.centre),
                radius: lanes(&|o| o.radius),
                axis: three(&|o| o.axis),
                front: lanes(&|o| o.front),
                eye: three(&|o| o.eye),
                small: lanes(&|o| o.small),
            }
        });
        Self { fours, boxes, casters: [(NO_PLANES, [0.0; 3]); MOST], which: [0; MOST], count }
    }

    /// The maps an object with these bounds (centre, half size, radius) may fall in, one bit each.
    fn left(&self, [x, y, z, ex, ey, ez, r]: [f32; 7]) -> u32 {
        let mut left = 0;
        // SAFETY: SSE2 arithmetic only. The comments name ARK's instructions; every sum is in its order.
        unsafe {
            let (at, r) = ([_mm_set1_ps(x), _mm_set1_ps(y), _mm_set1_ps(z)], _mm_set1_ps(r));
            for (f, s) in self.fours[..self.count.div_ceil(4)].iter().enumerate() {
                let [dx, dy, dz] = std::array::from_fn(|k| _mm_sub_ps(s.centre[k], at[k]));
                let [ax, ay, az] = s.axis;
                let square = |v| _mm_mul_ps(v, v);
                let sum = |x, y, z| _mm_add_ps(_mm_add_ps(y, x), z);
                // 39596d1..39596e2
                let along = sum(_mm_mul_ps(dx, ax), _mm_mul_ps(dy, ay), _mm_mul_ps(dz, az));
                // 39596e6..395971e
                let minus = _mm_set1_ps(-0.0);
                let off = |a, d| _mm_add_ps(_mm_mul_ps(_mm_xor_ps(a, minus), along), d);
                let aside = sum(square(off(ax, dx)), square(off(ay, dy)), square(off(az, dz)));
                let reach = square(_mm_add_ps(r, s.radius));
                // 395974b, 3959768, 3959771 with 395978f
                let too_far = _mm_cmpge_ps(aside, reach);
                let behind = _mm_cmpge_ps(_mm_sub_ps(along, r), s.front);
                let beyond = _mm_andnot_ps(_mm_cmpge_ps(along, _mm_setzero_ps()), _mm_cmpgt_ps(sum(square(dx), square(dy), square(dz)), reach));
                // 3959866..39598a8
                let [vx, vy, vz] = std::array::from_fn(|k| square(_mm_sub_ps(at[k], s.eye[k])));
                let tiny = _mm_cmpgt_ps(_mm_mul_ps(sum(vx, vy, vz), s.small), square(r));
                let no = _mm_or_ps(_mm_or_ps(too_far, behind), _mm_or_ps(beyond, tiny));
                left |= (!_mm_movemask_ps(no) as u32 & 0xf) << (f * 4);
            }
            left &= u32::MAX >> (32 - self.count);
            let mut ask = left;
            while ask != 0 {
                let i = ask.trailing_zeros() as usize;
                ask &= ask - 1;
                if self.boxes[i].misses(at, [ex, ey, ez]) {
                    left &= !(1 << i);
                }
            }
        }
        left
    }
}

impl Box_ {
    /// `!FConvexVolume::IntersectBox(origin, extent)` (2a4de50).
    unsafe fn misses(&self, [x, y, z]: [__m128; 3], extent: [f32; 3]) -> bool {
        // SAFETY: SSE2 arithmetic only.
        unsafe {
            let size = |v| _mm_andnot_ps(_mm_set1_ps(-0.0), v);
            let [ex, ey, ez] = extent.map(|e| size(_mm_set1_ps(e)));
            self.planes[..self.fours].iter().any(|&[nx, ny, nz, w]| {
                let dot = |a, b, c| _mm_add_ps(_mm_add_ps(b, a), c);
                let away = _mm_sub_ps(dot(_mm_mul_ps(nx, x), _mm_mul_ps(ny, y), _mm_mul_ps(nz, z)), w);
                let push = dot(_mm_mul_ps(size(nx), ex), _mm_mul_ps(size(ny), ey), _mm_mul_ps(size(nz), ez));
                _mm_movemask_ps(_mm_cmplt_ps(push, away)) != 0
            })
        }
    }
}

/// One object of the tree (`FPrimitiveSceneInfoCompact`), copied whole: it is one line of memory.
type Object = [u32; 16];

fn bounds(o: &Object) -> [f32; 7] {
    std::array::from_fn(|i| f32::from_bits(o[object::BOUNDS / 4 + i]))
}

/// Asks the processor to fetch this memory now, so it is there when it is needed.
fn soon(at: usize) {
    // SAFETY: a hint; any address is allowed.
    unsafe { _mm_prefetch::<_MM_HINT_T0>(std::ptr::with_exposed_provenance(at)) }
}

/// Kept between frames so that walking the tree asks for no memory of its own.
#[derive(Default)]
struct Walk {
    /// Branches still to visit: node, centre, size of its children and how far their centres are.
    open: Vec<(usize, [f32; 3], f32, f32)>,
    /// Where the objects of each visited node are, and how many.
    nodes: Vec<(usize, usize)>,
    /// Objects with maps left for ARK: address, object, its data and those maps.
    left: Vec<(usize, u32)>,
    /// Checking only: every object met.
    met: Vec<usize>,
}

static WALK: Mutex<Walk> = Mutex::new(Walk { open: Vec::new(), nodes: Vec::new(), left: Vec::new(), met: Vec::new() });

impl Walk {
    /// ARK's walk (3959d3b..395a0a8): children in order onto a stack, then the node's own objects, then the last child first.
    fn visit(&mut self, tree: usize, s: &Shadows) -> Option<()> {
        self.open.clear();
        self.nodes.clear();
        let [size, away] = field::<[f32; 2]>(tree, tree::CHILD_SIZE)?;
        self.open.push((tree, field(tree, tree::CENTRE)?, size, away));
        // The map that last wanted a branch is asked first: the answer is the same in any order.
        let mut last = 0;
        while let Some((at, centre, size, away)) = self.open.pop() {
            let children = field::<[usize; 8]>(at, node::CHILDREN)?;
            children.iter().filter(|c| **c != 0).for_each(|c| soon(c + node::BELOW));
            for (i, child) in children.into_iter().enumerate().filter(|(_, c)| *c != 0) {
                if field::<u32>(child, node::BELOW)? & 0x7fff_ffff == 0 {
                    continue;
                }
                let centre: [f32; 3] = std::array::from_fn(|k| away * if i >> k & 1 != 0 { 1.0 } else { -1.0 } + centre[k]);
                let wanted = (0..s.count).map(|m| (last + m) % s.count).find(|m| {
                    let (casters, shift) = &s.casters[*m];
                    // SAFETY: SSE2 arithmetic only.
                    !unsafe { casters.misses(std::array::from_fn(|k| _mm_set1_ps(shift[k] + centre[k])), [size; 3]) }
                });
                if let Some(map) = wanted {
                    last = map;
                    (0..6).for_each(|line| soon(child + line * 64));
                    soon(child + node::MORE);
                    let next = size * 0.5 * 1.0625;
                    self.open.push((child, centre, next, size - next));
                }
            }
            let count = usize::try_from(field::<i32>(at, node::COUNT)?).ok()?;
            if count != 0 {
                let more = field::<usize>(at, node::MORE)?;
                self.nodes.push((if more == 0 { at } else { more }, count));
            }
        }
        Some(())
    }

    fn test(&mut self, s: &Shadows, keep_all: bool) -> Option<()> {
        self.left.clear();
        self.met.clear();
        for (i, &(from, count)) in self.nodes.iter().enumerate() {
            if let Some(&(next, n)) = self.nodes.get(i + 2) {
                (0..n.min(16)).for_each(|k| soon(next + k * 64));
            }
            for at in (0..count).map(|k| from + k * 64) {
                let object = field::<Object>(at, 0)?;
                if keep_all {
                    self.met.push(at);
                }
                if object[object::FLAGS / 4] & object::CASTS != 0 {
                    let left = s.left(bounds(&object));
                    if left != 0 {
                        self.left.push((at, left));
                    }
                }
            }
        }
        Some(())
    }

    /// Fetches what ARK is about to read of the objects a few places on: the object, its proxy, and its meshes.
    fn ahead(&self, i: usize) {
        let info = |k: usize| self.left.get(i + k).and_then(|o| field::<[usize; 2]>(o.0, 0));
        if let Some([info, proxy]) = info(12) {
            [info, info + 0x40, info + 0xf8, proxy, proxy + 0x40, proxy + 0x80].into_iter().for_each(soon);
        }
        if let Some(list) = info(8).and_then(|[info, _]| field::<usize>(info, MESHES)) {
            soon(list);
        }
        if let Some((list, n)) = info(4).and_then(|[info, _]| Some((field::<usize>(info, MESHES)?, field::<i32>(info, MESHES + 8)?))) {
            for mesh in (0..n.clamp(0, 4) as usize).filter_map(|k| field::<usize>(list, k * 8)) {
                [mesh, mesh + 0x40, mesh + 0x80, mesh + 0xc0].into_iter().for_each(soon);
            }
        }
    }
}

/// ARK's own code for one object over the maps with a bit set.
unsafe fn stock_over(s: &Shadows, mut bits: u32, renderer: usize, object: usize, translucent: u8) {
    let (mut some, mut n) = ([0usize; MOST], 0);
    while bits != 0 {
        some[n] = s.which[bits.trailing_zeros() as usize];
        n += 1;
        bits &= bits - 1;
    }
    let list = |data: &[usize; MOST], count| List { data: data.as_ptr(), count, room: MOST as i32 };
    let (none, some) = (list(&[0; MOST], 0), list(&some, n as i32));
    // SAFETY: the engine's own call; it only reads the lists.
    unsafe { transmute_addr::<OneFn>(ONE.load(Relaxed))(renderer, object, std::ptr::from_ref(&none) as usize, std::ptr::from_ref(&some) as usize, translucent) }
}

/// A stand-in for the renderer and its scene, for the parts of ARK's function that come before and after the walk: it reads
/// nothing else of either.
#[repr(C)]
struct Stage {
    renderer: [usize; 2],
    scene: [usize; (TREE + tree::SIZE) / 8],
}

static STAGE: Mutex<Stage> = Mutex::new(Stage { renderer: [0; 2], scene: [0; (TREE + tree::SIZE) / 8] });

impl Stage {
    fn set(&mut self, meshes: i32) -> usize {
        self.renderer[SCENE / 8] = std::ptr::from_ref(&self.scene) as usize;
        self.scene[MESH_COUNT / 8] = meshes as u32 as usize;
        std::ptr::from_ref(&self.renderer) as usize
    }
}

/// The whole job done our way; none when anything is not the plain case, before anything has been changed.
fn ours(renderer: usize, per_object: usize, whole: usize, translucent: u8, check: bool) -> Option<()> {
    if field::<i32>(per_object, 8)? != 0 {
        return None;
    }
    let scene = field::<usize>(renderer, SCENE)?;
    let shadows = Shadows::read(whole)?;
    let mut walk = WALK.try_lock().ok()?;
    walk.visit(scene + TREE, &shadows)?;
    walk.test(&shadows, check)?;
    let mut stage = STAGE.try_lock().ok()?;
    if check {
        check::same_walk(&walk, &mut stage, (scene, per_object, whole, translucent));
    }
    // SAFETY: the engine's own call. With an empty tree it only readies the maps' lists, as it does before every walk.
    unsafe { transmute_addr::<GatherFn>(GATHER.load(Relaxed))(stage.set(field(scene, MESH_COUNT)?), per_object, whole, translucent) };
    for (i, &(object, left)) in walk.left.iter().enumerate() {
        walk.ahead(i);
        // SAFETY: an object of the scene and maps of this frame, as ARK passes them.
        unsafe { stock_over(&shadows, left, renderer, object, translucent) };
    }
    if check {
        check::left_out(&walk, &shadows, renderer, translucent);
    }
    Some(())
}

unsafe extern "system" fn gather(renderer: usize, per_object: usize, whole: usize, translucent: u8) {
    // SAFETY: the engine's own call.
    let stock = || unsafe { transmute_addr::<GatherFn>(GATHER.load(Relaxed))(renderer, per_object, whole, translucent) };
    if !opt_registry::is_enabled(ids::VISFIX_SHADOW_GATHER) {
        return stock();
    }
    let mine = |check| ours(renderer, per_object, whole, translucent, check);
    if checking() { check::run(stock, mine) } else { mine(false).unwrap_or_else(stock) }
}

fn checking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARK_SHADOW_CHECK").is_ok_and(|v| v == "1"))
}

mod check {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64};
    use std::time::Instant;

    static TURNS: AtomicU64 = AtomicU64::new(0);
    /// Nanoseconds of ARK's way and of ours.
    static NANOS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    /// Objects met, pairs of object and map left for ARK, pairs ARK then added, pairs left out that ARK would have added (must
    /// be 0), walks that met other objects than ARK's (must be 0), and times ARK had to do it all.
    static TALLY: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    /// Which of the tallies an added pair belongs to, 0 for none.
    static ADDS: AtomicUsize = AtomicUsize::new(0);
    static LISTENING: AtomicBool = AtomicBool::new(false);
    static HEARD: Mutex<Vec<usize>> = Mutex::new(Vec::new());

    /// ARK's way, ours, and ours with every answer checked, in turn.
    pub fn run(stock: impl Fn(), mine: impl Fn(bool) -> Option<()>) {
        let turn = TURNS.fetch_add(1, Relaxed);
        let began = Instant::now();
        let done = if turn % 3 == 0 { Some(stock()) } else { mine(turn % 3 == 2) };
        if turn % 3 != 2 {
            NANOS[(turn % 3) as usize].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        }
        if done.is_none() {
            TALLY[5].fetch_add(1, Relaxed);
            stock();
        }
        if turn % 1500 == 1499 {
            let each = (turn + 1) as f64 / 3.0;
            let per = |n: &AtomicU64| n.load(Relaxed) as f64 / each;
            crate::log(&format!(
                "visfix: shadow gather check: {} pairs left out that ARK adds and {} walks that differ (both must be 0), {} times left to ARK; each time {:.0} objects, {:.0} pairs left for ARK, {:.0} added; {:.0} us ARK's way, {:.0} us ours, over {each:.0} times",
                TALLY[3].load(Relaxed), TALLY[4].load(Relaxed), TALLY[5].load(Relaxed), per(&TALLY[0]), per(&TALLY[1]), per(&TALLY[2]), per(&NANOS[0]) / 1e3, per(&NANOS[1]) / 1e3
            ));
            TURNS.store(0, Relaxed);
            [&TALLY[0], &TALLY[1], &TALLY[2], &NANOS[0], &NANOS[1]].into_iter().for_each(|n| n.store(0, Relaxed));
        }
    }

    /// ARK walks a copy of the tree's root, and the objects it meets are only written down.
    pub fn same_walk(walk: &Walk, stage: &mut Stage, (scene, per_object, whole, translucent): (usize, usize, usize, u8)) {
        let Some(root) = field::<[usize; tree::SIZE / 8]>(scene, TREE) else { return };
        stage.scene[TREE / 8..].copy_from_slice(&root);
        HEARD.lock().unwrap().clear();
        LISTENING.store(true, Relaxed);
        unsafe { transmute_addr::<GatherFn>(GATHER.load(Relaxed))(stage.set(0), per_object, whole, translucent) };
        LISTENING.store(false, Relaxed);
        stage.scene[TREE / 8..].fill(0);
        // The object itself, as the root's own list was copied.
        let same = walk.met.iter().map(|at| field::<usize>(*at, 0).unwrap_or(0)).eq(HEARD.lock().unwrap().iter().copied());
        TALLY[4].fetch_add(!same as u64, Relaxed);
        TALLY[0].fetch_add(walk.met.len() as u64, Relaxed);
        TALLY[1].fetch_add(walk.left.iter().map(|o| o.1.count_ones() as u64).sum(), Relaxed);
        ADDS.store(2, Relaxed);
    }

    /// ARK runs over what was left out.
    pub fn left_out(walk: &Walk, s: &Shadows, renderer: usize, translucent: u8) {
        ADDS.store(3, Relaxed);
        let mut left = walk.left.iter().peekable();
        for &at in &walk.met {
            let kept = left.next_if(|o| o.0 == at).map_or(0, |o| o.1);
            unsafe { stock_over(s, !kept & (u32::MAX >> (32 - s.count)), renderer, at, translucent) };
        }
        ADDS.store(0, Relaxed);
    }

    pub unsafe extern "system" fn one(renderer: usize, object: usize, per_object: usize, whole: usize, translucent: u8) {
        if LISTENING.load(Relaxed) {
            return HEARD.lock().unwrap().push(field(object, 0).unwrap_or(0));
        }
        unsafe { transmute_addr::<OneFn>(ONE.load(Relaxed))(renderer, object, per_object, whole, translucent) }
    }

    pub unsafe extern "system" fn add(shadow: usize, object: usize, views: usize) {
        let tally = ADDS.load(Relaxed);
        if tally != 0 {
            TALLY[tally].fetch_add(1, Relaxed);
        }
        unsafe { transmute_addr::<AddFn>(ADD.load(Relaxed))(shadow, object, views) }
    }
}

/// The address a `mov rcx,[rip+..]` at `at` reads.
fn loads(at: usize) -> Option<usize> {
    let code = field::<[u8; 3]>(at, 0)?;
    (code == [0x48, 0x8b, 0x0d]).then_some(at.wrapping_add_signed(field::<i32>(at, 3)? as isize) + 7)
}

pub(super) fn install() {
    let at = |name| crate::ue::sym(name).ok_or("not found");
    let hooked = at(SYM_GATHER).and_then(|gather_at| {
        let one_at = at(SYM_ONE)?;
        for (to, offset) in SETTINGS.iter().zip(LOADS_SETTING) {
            to.store(loads(one_at + offset).ok_or("not the code expected")?, Relaxed);
        }
        ONE.store(one_at, Relaxed);
        // SAFETY: whole-instruction prologues of functions with these signatures.
        unsafe {
            if checking() {
                crate::host::hook_detour(at(SYM_ADD)?, PROLOGUE_ADD, fn_addr(check::add as AddFn), &ADD)?;
                crate::host::hook_detour(one_at, PROLOGUE_ONE, fn_addr(check::one as OneFn), &ONE)?;
            }
            crate::host::hook_detour(gather_at, PROLOGUE_GATHER, fn_addr(gather as GatherFn), &GATHER)
        }
    });
    match hooked {
        Ok(_) => crate::log("visfix: shadow gather installed"),
        Err(why) => crate::log(&format!("visfix: shadow gather skipped ({why})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ARK's tests for one map, written out from its machine code.
    fn stock_says_no(s: &One, planes: &[[f32; 4]], b: [f32; 7]) -> bool {
        let [x, y, z, ex, ey, ez, r] = b;
        let (dx, dy, dz) = (s.centre[0] - x, s.centre[1] - y, s.centre[2] - z);
        let [ax, ay, az] = s.axis;
        let along = dy * ay + dx * ax + dz * az;
        let (px, py, pz) = (-ax * along + dx, -ay * along + dy, -az * along + dz);
        let reach = r + s.radius;
        let hits = py * py + px * px + pz * pz < reach * reach && along - r < s.front && (0.0 <= along || dy * dy + dx * dx + dz * dz <= reach * reach);
        let (vx, vy, vz) = (x - s.eye[0], y - s.eye[1], z - s.eye[2]);
        let tiny = (vy * vy + vx * vx + vz * vz) * s.small > r * r;
        let inside = planes.iter().all(|[nx, ny, nz, w]| ny.abs() * ey.abs() + nx.abs() * ex.abs() + nz.abs() * ez.abs() >= ny * y + nx * x + nz * z - w);
        !hits || tiny || !inside
    }

    #[test]
    fn four_at_a_time_says_what_ark_says() {
        let mut seed = 7u64;
        let mut next = |to: f32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 2.0 * to
        };
        let (mut no, mut yes) = (0, 0);
        for _ in 0..400 {
            let count = 1 + (next(1.0).abs() * 15.0) as usize;
            let mut ones = [One::default(); MOST];
            let mut planes = [[[0f32; 4]; 8]; MOST];
            for (one, planes) in ones.iter_mut().zip(&mut planes) {
                let axis: [f32; 3] = std::array::from_fn(|_| next(1.0));
                let long = axis.iter().map(|a| a * a).sum::<f32>().sqrt();
                *one = One {
                    centre: std::array::from_fn(|_| next(20000.0)),
                    radius: next(30000.0).abs(),
                    axis: axis.map(|a| a / long),
                    front: next(60000.0),
                    eye: std::array::from_fn(|_| next(5000.0)),
                    small: if next(1.0) > 0.0 { 0.0009 } else { 0.0 },
                };
                *planes = std::array::from_fn(|_| {
                    let n: [f32; 3] = std::array::from_fn(|_| next(1.0));
                    [n[0], n[1], n[2], next(9000.0).abs() + 9000.0]
                });
            }
            let boxes = std::array::from_fn(|i| Box_ {
                // Four planes lie side by side: their X, then Y, Z and W.
                planes: std::array::from_fn(|f| std::array::from_fn(|k| unsafe { _mm_loadu_ps(std::array::from_fn::<f32, 4, _>(|p| if f < 2 { planes[i][f * 4 + p][k] } else { 0.0 }).as_ptr()) })),
                fours: 2,
            });
            let s = Shadows::of(&ones, boxes, count);
            for i in 0..200 {
                let mut b: [f32; 7] = std::array::from_fn(|k| if k < 3 { next(30000.0) } else { next(900.0).abs() });
                if i == 0 {
                    b[0] = f32::NAN;
                }
                let left = s.left(b);
                assert_eq!(left >> (count - 1) >> 1, 0, "no map that isn't there");
                for (m, one) in ones[..count].iter().enumerate() {
                    if i == 0 {
                        assert_eq!(left >> m & 1, 1, "broken bounds are ARK's to judge");
                        continue;
                    }
                    let left_out = left >> m & 1 == 0;
                    assert_eq!(left_out, stock_says_no(one, &planes[m], b));
                    if left_out { no += 1 } else { yes += 1 }
                }
            }
        }
        assert!(no > 10_000 && yes > 10_000, "{no} left out, {yes} kept: both must be common");
    }

    /// A root with two objects and three children: one wanted, one out of the way, one empty.
    #[test]
    fn the_walk_meets_the_nodes_ark_meets_in_its_order() {
        let block = |n: usize| Box::leak(vec![0u64; n / 8].into_boxed_slice());
        let at = |b: &[u64]| b.as_ptr().expose_provenance();
        let floats = |a: f32, b: f32| a.to_bits() as u64 | (b.to_bits() as u64) << 32;
        let node = |objects: u64, below: u64| {
            let n = block(0x480);
            (n[node::COUNT / 8], n[node::BELOW / 8]) = (objects, below);
            n
        };
        let (near, far, empty) = (at(node(3, 3)), at(node(1, 1)), at(node(0, 0)));
        let root = block(tree::SIZE);
        (root[node::COUNT / 8], root[tree::CHILD_SIZE / 8]) = (2, floats(500.0, 500.0));
        // Child 1 lies towards +X, child 0 and 2 towards -X.
        for (i, child) in [far, near, empty].into_iter().enumerate() {
            root[node::CHILDREN / 8 + i] = child as u64;
        }
        // One map that wants everything with X above 100: the plane -X = -100.
        let all = |v| unsafe { _mm_set1_ps(v) };
        let mut planes = NO_PLANES;
        (planes.planes[0], planes.fours) = ([all(-1.0), all(0.0), all(0.0), all(-100.0)], 1);
        let mut s = Shadows::of(&[One::default(); MOST], [NO_PLANES; MOST], 1);
        s.casters[0] = (planes, [0.0; 3]);
        let mut walk = Walk::default();
        walk.visit(at(root), &s).unwrap();
        assert_eq!(walk.nodes, [(at(root), 2), (near, 3)]);
    }

    #[test]
    fn a_setting_is_found_from_the_code_that_loads_it() {
        let mut code = vec![0u8; 64];
        code[..7].copy_from_slice(&[0x48, 0x8b, 0x0d, 0x10, 0, 0, 0]);
        let at = code.as_ptr().expose_provenance();
        assert_eq!(loads(at), Some(at + 7 + 0x10));
        assert_eq!(loads(at + 1), None);
    }
}
