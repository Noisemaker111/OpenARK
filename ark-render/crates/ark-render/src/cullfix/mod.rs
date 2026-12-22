//! Draws nobody can see, dropped on the graphics card just before they run.
//!
//! ARK draws a hill's far side, and the plants behind it, in full: at a base 3.4 of the colour pass's 3.9 million
//! triangles ended up behind something. The early-depth pass has already drawn the scene's solid shapes when the
//! colour pass starts, so what is hidden is known by then, just never asked.
//!
//! `gather` lists the view's draws and their boxes, on a thread of ours while the engine records and runs the early-depth
//! pass. A job put in front of the colour pass (`tiles.hlsl`, `test.hlsl`)
//! compares each box's nearest corner with the farthest depth under it and writes the draws' arguments, so a fully
//! hidden draw runs with no instances and a row of plants loses its hidden ends. ARK records each draw as a command with four spare bytes: `draw_mesh` puts the
//! draw's number there and makes the command use those arguments. A dropped draw could not have changed a pixel: every
//! one of its pixels would have failed the depth test. When anything is unexpected the draw runs as recorded.
//!
//! `ARK_CULL_CHECK=1` draws the dropped draws anyway every 120th frame and logs how many of their pixels showed (must
//! be 0), with the draws and triangles dropped. To rebuild a shader: `frame-replay --compile <x.hlsl> <x.dxbc>`.

mod boxes;
mod gather;
mod gpu;

use std::cell::UnsafeCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::{AcqRel, Acquire, Relaxed, Release}};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use game_toolkit::call::{fn_addr, transmute_addr};
use game_toolkit::ptr::GamePtr;

use crate::opt_registry::{self, ids};
use gather::{Draws, Kinds};

const SYM_BASE_PASS: &str = "?RenderBasePass@FDeferredShadingSceneRenderer@@QEAA_NAEAVFRHICommandListImmediate@@@Z";
/// push rbx; push rsi; sub rsp,48h; test dword [rcx+44h],2000000h
const PROLOGUE_BASE_PASS: &[u8] = &[0x40, 0x53, 0x56, 0x48, 0x83, 0xec, 0x48, 0xf7, 0x41, 0x44, 0x00, 0x00, 0x00, 0x02];
const SYM_DEPTH_PASS: &str = "?RenderPrePass@FDeferredShadingSceneRenderer@@AEAA_NAEAVFRHICommandListImmediate@@@Z";
/// mov [rsp+18h],rbx; mov [rsp+20h],rsi; push rdi; sub rsp,40h
const PROLOGUE_DEPTH_PASS: &[u8] = &[0x48, 0x89, 0x5c, 0x24, 0x18, 0x48, 0x89, 0x74, 0x24, 0x20, 0x57, 0x48, 0x83, 0xec, 0x40];
const SYM_DRAW_MESH: &str = "?DrawMesh@FMeshDrawingPolicy@@QEBAXAEAVFRHICommandList@@AEBUFMeshBatch@@H@Z";
/// mov [rsp+18h],r8; mov [rsp+8],rcx; push rbx; push rbp; push rsi; push rdi; push r12
const PROLOGUE_DRAW_MESH: &[u8] = &[0x4c, 0x89, 0x44, 0x24, 0x18, 0x48, 0x89, 0x4c, 0x24, 0x08, 0x53, 0x55, 0x56, 0x57, 0x41, 0x54];
const SYM_DRAW_COMMAND: &str = "?ExecuteAndDestruct@?$FRHICommand@UFRHICommandDrawIndexedPrimitive@@@@SAXAEAVFRHICommandListBase@@PEAUFRHICommandBase@@@Z";
const SYM_CLUMPS_VTABLE: &str = "??_7FHierarchicalStaticMeshSceneProxy@@6B@";
const SYM_GROUND_VTABLE: &str = "??_7FLandscapeComponentSceneProxy@@6B@";

/// `FSceneRenderer`
mod renderer {
    pub const SCENE: usize = 0x8;
    pub const VIEWS: usize = 0x90;
    pub const EARLY_DEPTH_MODE: usize = 0x190;
}
/// `FViewInfo`
mod view {
    pub const RECT: usize = 0x30;
    pub const TO_CLIP: usize = 0xf0;
    pub const SHIFT: usize = 0x184;
    pub const IS_SCENE_CAPTURE: usize = 0x7e7;
    pub const IS_REFLECTION: usize = 0x808;
}
/// `FRHICommandListBase`
mod list {
    pub const LINK: usize = 0x10;
    pub const COUNT: usize = 0x1c;
    pub const CONTEXT: usize = 0x28;
}
/// `FRHICommandDrawIndexedPrimitive`
mod draw {
    pub const RUN: usize = 0x8;
    pub const INDEX_BUFFER: usize = 0x10;
    pub const TYPE: usize = 0x18;
    pub const BASE_VERTEX: usize = 0x1c;
    pub const FIRST_INSTANCE: usize = 0x20;
    pub const FIRST_INDEX: usize = 0x28;
    pub const TRIANGLES: usize = 0x2c;
    pub const INSTANCES: usize = 0x30;
    /// Padding: ours to use.
    pub const TAG: usize = 0x34;
}
/// `IRHICommandContext::RHIDrawIndexedPrimitiveIndirect`
const CONTEXT_DRAW_INDIRECT: usize = 0x2a0;
/// `PT_TriangleList`
const TRIANGLES: u32 = 0;

pub(crate) const MAX_SLOTS: usize = 16384;
pub(crate) const MAX_BOXES: usize = 65536;
const INSPECT_EVERY: u32 = 120;

/// One recorded draw, as `test.hlsl` reads it.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Slot {
    pub indices: u32,
    pub instances: u32,
    pub first_index: u32,
    pub base_vertex: i32,
    pub first_instance: u32,
    pub first_box: u32,
    pub boxes: u32,
    pub unused: u32,
}

/// The constants both shaders read.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct View {
    pub to_clip: [[f32; 4]; 4],
    pub shift: [f32; 3],
    pub slots: u32,
    pub size: [u32; 2],
    pub tiles: [u32; 2],
    pub inspect: u32,
    pub unused: [u32; 3],
}

/// A pass's states, in order; `FREE` again at the end.
const FREE: u32 = 0;
const TAKEN: u32 = 1;
const QUEUED: u32 = 2;
const LISTING: u32 = 3;
const NO_LIST: u32 = 4;
const READY: u32 = 5;
const TESTED: u32 = 6;
const PLAIN: u32 = 7;

/// One pass, from its list of draws to the end of its run. The next can start before the last has run.
pub(crate) struct Pass {
    state: AtomicU32,
    /// `FRHICommandBase` (next, run) of the test job and of the end marker, then this pass's index.
    start: UnsafeCell<[usize; 3]>,
    end: UnsafeCell<[usize; 3]>,
    /// The renderer, scene and view being drawn.
    of: UnsafeCell<[usize; 3]>,
    pub view: UnsafeCell<View>,
    pub draws: UnsafeCell<Draws>,
    /// Draws and triangles recorded in a checked pass, with a box or not.
    recorded: AtomicU32,
    triangles: AtomicUsize,
    list_us: AtomicU32,
    wait_us: AtomicU32,
}
// SAFETY: `state` says whose the cells are: the thread that took the pass fills it until `QUEUED`, the one thread that
// moved it to `LISTING` fills the list, and from `READY` until `FREE` everyone only reads.
unsafe impl Sync for Pass {}

type BasePassFn = unsafe extern "system" fn(usize, usize) -> u8;
type DrawMeshFn = unsafe extern "system" fn(usize, usize, usize, i32);
type CommandFn = unsafe extern "system" fn(usize, usize);
type DrawIndirectFn = unsafe extern "system" fn(usize, u32, usize, usize, u32);

static ORIG_BASE_PASS: AtomicUsize = AtomicUsize::new(0);
static ORIG_DEPTH_PASS: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_MESH: AtomicUsize = AtomicUsize::new(0);
static DRAW_COMMAND: AtomicUsize = AtomicUsize::new(0);
static KINDS: OnceLock<Kinds> = OnceLock::new();
/// 1 + the index of the pass whose list was started with the early-depth pass.
static PENDING: AtomicUsize = AtomicUsize::new(0);
/// 1 + the index of the pass being recorded.
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static GIVEN_UP: AtomicBool = AtomicBool::new(false);
static FRAMES: AtomicU32 = AtomicU32::new(0);
static GPU: Mutex<Option<gpu::Gpu>> = Mutex::new(None);

fn passes() -> &'static [Pass; 3] {
    static PASSES: OnceLock<Box<[Pass; 3]>> = OnceLock::new();
    PASSES.get_or_init(|| {
        Box::new(std::array::from_fn(|i| Pass {
            state: AtomicU32::new(FREE),
            start: UnsafeCell::new([0, 0, i]),
            end: UnsafeCell::new([0, 0, i]),
            of: UnsafeCell::default(),
            view: UnsafeCell::default(),
            draws: UnsafeCell::default(),
            recorded: AtomicU32::new(0),
            triangles: AtomicUsize::new(0),
            list_us: AtomicU32::new(0),
            wait_us: AtomicU32::new(0),
        }))
    })
}

fn checking() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARK_CULL_CHECK").is_ok_and(|v| v == "1"))
}

fn give_up(why: &str) {
    if !GIVEN_UP.swap(true, Relaxed) {
        crate::log(&format!("cullfix: hidden draws left alone: {why}"));
    }
}

/// Says so, a few times, when a clump's tree gives boxes that don't fit the run they were asked for.
fn odd_rows(which: &str, first: u32, last: u32, boxes: &[boxes::Bounds]) {
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Relaxed) < 5 {
        let plants: Vec<_> = boxes.iter().map(|b| b.plants).collect();
        crate::log(&format!("cullfix: plants {first}..={last} got {which} boxes for {plants:?}"));
    }
}

fn at(addr: usize) -> Option<GamePtr<()>> {
    GamePtr::new(addr)
}

fn read<T: Copy>(addr: usize, off: usize) -> Option<T> {
    at(addr)?.read_at(off)
}

/// Puts one of our own commands at the end of a command list.
fn append(list: usize, node: &UnsafeCell<[usize; 3]>, run: CommandFn) -> Option<()> {
    let address = node.get().expose_provenance();
    let link: usize = read(list, list::LINK)?;
    let count: u32 = read(list, list::COUNT)?;
    // SAFETY: a free pass's node; the list reads it only after the next line links it.
    unsafe {
        (*node.get())[0] = 0;
        (*node.get())[1] = fn_addr(run);
    }
    at(link)?.write_at(0, address);
    at(list)?.write_at(list::LINK, address);
    at(list)?.write_at(list::COUNT, count + 1);
    Some(())
}

/// Takes a free pass for the player's own view when it has an early-depth pass, ready to be listed.
unsafe fn take(renderer: usize) -> Option<usize> {
    let r = at(renderer)?;
    let (views, count) = r.read_at::<(usize, i32)>(renderer::VIEWS)?;
    if count != 1 || r.read_at::<i32>(renderer::EARLY_DEPTH_MODE)? == 0 {
        return None;
    }
    let v = at(views)?;
    let [left, top, right, bottom] = v.read_at::<[i32; 4]>(view::RECT)?;
    if v.read_at::<u8>(view::IS_SCENE_CAPTURE)? != 0 || v.read_at::<u8>(view::IS_REFLECTION)? != 0 || left != 0 || top != 0 || right < 64 || bottom < 64 {
        return None;
    }
    let size = [right as u32, bottom as u32];
    let inspect = checking() && FRAMES.fetch_add(1, Relaxed) % INSPECT_EVERY == INSPECT_EVERY - 1;
    let of = [renderer, r.read_at(renderer::SCENE)?, views];
    let wanted = View {
        to_clip: v.read_at(view::TO_CLIP)?,
        shift: v.read_at(view::SHIFT)?,
        size,
        tiles: size.map(|n| n.div_ceil(64) * 8),
        inspect: inspect as u32,
        ..View::default()
    };
    let index = passes().iter().position(|p| p.state.compare_exchange(FREE, TAKEN, AcqRel, Acquire).is_ok())?;
    let pass = &passes()[index];
    // SAFETY: the state change above made this pass ours.
    unsafe {
        *pass.of.get() = of;
        *pass.view.get() = wanted;
    }
    pass.recorded.store(0, Relaxed);
    pass.triangles.store(0, Relaxed);
    pass.state.store(QUEUED, Release);
    Some(index)
}

/// Lists a queued pass's draws, unless another thread already is.
fn list_if_queued(pass: &Pass) {
    if pass.state.compare_exchange(QUEUED, LISTING, AcqRel, Acquire).is_err() {
        return;
    }
    let started = Instant::now();
    // SAFETY: the state change made the list ours. The view was complete before the pass was queued, and the render
    // thread frees nothing it shows before it has waited for this in `settle`.
    let listed = KINDS.get().and_then(|kinds| unsafe {
        let [_, scene, view] = *pass.of.get();
        (*pass.draws.get()).gather(scene, view, *kinds)
    });
    pass.list_us.store(started.elapsed().as_micros() as u32, Relaxed);
    pass.state.store(if listed.is_some() { READY } else { NO_LIST }, Release);
}

/// Waits until a taken pass has its list; frees it and says no when it can't have one.
fn settle(index: usize) -> bool {
    let pass = &passes()[index];
    let started = Instant::now();
    list_if_queued(pass);
    while pass.state.load(Acquire) == LISTING {
        std::hint::spin_loop();
    }
    pass.wait_us.store(started.elapsed().as_micros() as u32, Relaxed);
    let ready = pass.state.load(Acquire) == READY;
    if !ready {
        pass.state.store(FREE, Release);
    }
    ready
}

/// Drops a list that was started and is not wanted after all.
fn drop_pending() {
    if let Some(index) = PENDING.swap(0, AcqRel).checked_sub(1)
        && settle(index)
    {
        passes()[index].state.store(FREE, Release);
    }
}

/// Our own thread, asleep until a pass is queued.
fn lister() -> Option<&'static std::thread::Thread> {
    static LISTER: OnceLock<Option<std::thread::Thread>> = OnceLock::new();
    let work = || {
        loop {
            passes().iter().for_each(list_if_queued);
            std::thread::park();
        }
    };
    LISTER.get_or_init(|| std::thread::Builder::new().name("ark-hidden-draws".into()).spawn(work).ok().map(|h| h.thread().clone())).as_ref()
}

fn on() -> bool {
    opt_registry::is_enabled(ids::CULLFIX_HIDDEN_DRAWS) && !GIVEN_UP.load(Relaxed)
}

unsafe extern "system" fn depth_pass(renderer: usize, commands: usize) -> u8 {
    drop_pending();
    // SAFETY: the render thread, with the arguments the engine passed.
    if on() && let Some(thread) = lister() && let Some(index) = unsafe { take(renderer) } {
        PENDING.store(index + 1, Release);
        thread.unpark();
    }
    let original: BasePassFn = unsafe { transmute_addr(ORIG_DEPTH_PASS.load(Relaxed)) };
    unsafe { original(renderer, commands) }
}

/// The listed pass to record for this renderer, if there is one.
unsafe fn begin(renderer: usize, commands: usize) -> Option<usize> {
    // SAFETY: this thread took the pending pass and nobody writes `of` while it is taken.
    let ours = |i: &usize| unsafe { (*passes()[*i].of.get())[0] } == renderer;
    let index = match PENDING.load(Acquire).checked_sub(1).filter(|i| on() && ours(i)) {
        Some(index) => {
            PENDING.store(0, Release);
            index
        }
        None => {
            drop_pending();
            if !on() {
                return None;
            }
            unsafe { take(renderer)? }
        }
    };
    if !settle(index) {
        return None;
    }
    if append(commands, &passes()[index].start, run_test).is_none() {
        passes()[index].state.store(FREE, Release);
        return None;
    }
    ACTIVE.store(index + 1, Release);
    Some(index)
}

unsafe extern "system" fn base_pass(renderer: usize, commands: usize) -> u8 {
    let original: BasePassFn = unsafe { transmute_addr(ORIG_BASE_PASS.load(Relaxed)) };
    // SAFETY: the render thread, with the arguments the engine passed.
    let Some(index) = (unsafe { begin(renderer, commands) }) else {
        return unsafe { original(renderer, commands) };
    };
    let drawn = unsafe { original(renderer, commands) };
    // The engine waits here for every thread that was recording.
    ACTIVE.store(0, Release);
    let pass = &passes()[index];
    if append(commands, &pass.end, run_end).is_none() {
        give_up("the command list went away");
    }
    drawn
}

/// Draws and triangles left out of a checked pass, by reason.
static LEFT_OUT: Mutex<BTreeMap<&'static str, (u32, usize)>> = Mutex::new(BTreeMap::new());

fn left_out(why: &'static str, triangles: usize) {
    let mut all = LEFT_OUT.lock().unwrap_or_else(|e| e.into_inner());
    let row = all.entry(why).or_default();
    *row = (row.0 + 1, row.1 + triangles);
}

unsafe extern "system" fn draw_mesh(policy: usize, commands: usize, mesh: usize, element: i32) {
    let original: DrawMeshFn = unsafe { transmute_addr(ORIG_DRAW_MESH.load(Relaxed)) };
    let active = ACTIVE.load(Acquire);
    if active == 0 {
        return unsafe { original(policy, commands, mesh, element) };
    }
    let before: Option<usize> = read(commands, list::LINK);
    unsafe { original(policy, commands, mesh, element) };
    let pass = &passes()[active - 1];
    // SAFETY: written before the pass became active.
    let (draws, inspect) = unsafe { (&*pass.draws.get(), (*pass.view.get()).inspect != 0) };
    let mut planned = gather::element_of(mesh, element).and_then(|e| draws.of(e)).map(|(first, slots)| (first..).zip(slots));
    let stock = DRAW_COMMAND.load(Relaxed);
    let mut next = before.and_then(|link| read::<usize>(link, 0));
    while let Some(node) = next.filter(|n| *n != 0).and_then(at) {
        next = node.read_at(0);
        if node.read_at::<usize>(draw::RUN) != Some(stock) {
            continue;
        }
        let field = |off| node.read_at::<u32>(off).unwrap_or(0);
        let recorded = [draw::TRIANGLES, draw::INSTANCES, draw::FIRST_INDEX, draw::BASE_VERTEX, draw::FIRST_INSTANCE, draw::TYPE].map(field);
        let plan = planned.as_mut().and_then(|p| p.next());
        let same = |s: &Slot| s.boxes > 0 && recorded == [s.indices / 3, s.instances, s.first_index, s.base_vertex as u32, s.first_instance, TRIANGLES];
        if inspect {
            let triangles = recorded[0] as usize * recorded[1] as usize;
            pass.recorded.fetch_add(1, Relaxed);
            pass.triangles.fetch_add(triangles, Relaxed);
            match plan {
                None => left_out("not listed", triangles),
                Some((_, s)) if s.boxes == 0 => left_out("no box", triangles),
                Some((_, s)) if !same(s) => left_out("recorded differently", triangles),
                _ => {}
            }
        }
        if let Some((slot, _)) = plan.filter(|(_, s)| same(s)) {
            node.write_at(draw::TAG, (active as u32 - 1) << 16 | slot);
            node.write_at(draw::RUN, fn_addr(run_draw as CommandFn));
        }
    }
}

/// The pass a command of ours belongs to, from the index after its header.
fn pass_of(node: usize) -> Option<&'static Pass> {
    passes().get(read::<usize>(node, 16)?)
}

unsafe extern "system" fn run_test(commands: usize, node: usize) {
    let Some(pass) = pass_of(node) else { return };
    let tested = pass.state.load(Acquire) == READY && {
        let mut gpu = GPU.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the list was finished before this command was recorded, and this thread owns the graphics context.
        let done = read(commands, list::CONTEXT).ok_or("no graphics context").and_then(|context| unsafe { gpu::test(&mut gpu, context, pass) });
        done.map_err(give_up).is_ok()
    };
    pass.state.store(if tested { TESTED } else { PLAIN }, Release);
}

unsafe extern "system" fn run_draw(commands: usize, node: usize) {
    let tag: u32 = read(node, draw::TAG).unwrap_or(u32::MAX);
    let tested = passes().get((tag >> 16) as usize).filter(|p| p.state.load(Relaxed) == TESTED);
    let sent = tested.and_then(|pass| {
        let context: usize = read(commands, list::CONTEXT)?;
        let f: usize = read(read(context, 0)?, CONTEXT_DRAW_INDIRECT)?;
        // SAFETY: the engine's own indirect draw, with the state the engine set for this draw.
        let f: DrawIndirectFn = unsafe { transmute_addr(f) };
        let (kind, indices): (u32, usize) = (read(node, draw::TYPE)?, read(node, draw::INDEX_BUFFER)?);
        let args = gpu::args_as_engine_buffer();
        let slot = (tag & 0xffff) as usize;
        unsafe { f(context, kind, indices, args, slot as u32 * 20) };
        if unsafe { (*pass.view.get()).inspect } != 0 {
            let mut gpu = GPU.lock().unwrap_or_else(|e| e.into_inner());
            // SAFETY: what the same draw dropped, counted.
            unsafe { gpu::count_pixels(&mut gpu, slot, || [1, 2].into_iter().for_each(|part| f(context, kind, indices, args, (MAX_SLOTS * part + slot) as u32 * 20))) };
        }
        Some(())
    });
    if sent.is_none() {
        let original: CommandFn = unsafe { transmute_addr(DRAW_COMMAND.load(Relaxed)) };
        unsafe { original(commands, node) };
    }
}

unsafe extern "system" fn run_end(_commands: usize, node: usize) {
    let Some(pass) = pass_of(node) else { return };
    // SAFETY: the pass has run and nothing records into it until it is free.
    if pass.state.load(Acquire) == TESTED && unsafe { (*pass.view.get()).inspect } != 0 {
        let mut gpu = GPU.lock().unwrap_or_else(|e| e.into_inner());
        match unsafe { gpu::findings(&mut gpu, pass) } {
            Ok(f) => {
                if f.odd[0] != 0 {
                    crate::log(&format!("cullfix: check: {} ranges made no sense; the first (draw, first plant, plants, first box, boxes, from, to, draws, plants of its first and last box): {:?}", f.odd[0], &f.odd[1..]));
                }
                crate::log(&format!(
                "cullfix: check: {} draws tested of {} recorded, {} dropped, {} shortened; {:.2} of {:.2} M triangles tested, {:.2} M dropped; {} boxes, listed in {} us, waited {} us; {} dropped draws showed {} pixels{}",
                f.tested, pass.recorded.load(Relaxed), f.dropped, f.shortened, f.tested_triangles as f64 / 1e6, pass.triangles.load(Relaxed) as f64 / 1e6,
                f.dropped_triangles as f64 / 1e6, f.boxes, pass.list_us.load(Relaxed), pass.wait_us.load(Relaxed), f.wrong_draws, f.wrong_pixels, f.worst
                ));
            }
            Err(why) => crate::log(&format!("cullfix: check failed: {why}")),
        }
        let left = std::mem::take(&mut *LEFT_OUT.lock().unwrap_or_else(|e| e.into_inner()));
        let rows: Vec<String> = left.iter().map(|(why, (n, t))| format!("{why}: {n} draws {:.2} M", *t as f64 / 1e6)).collect();
        crate::log(&format!("cullfix: check left out: {}", rows.join("; ")));
    }
    pass.state.store(FREE, Release);
}

pub fn install() {
    let sym = crate::ue::sym;
    let names = [SYM_BASE_PASS, SYM_DEPTH_PASS, SYM_DRAW_MESH, SYM_DRAW_COMMAND, SYM_CLUMPS_VTABLE, SYM_GROUND_VTABLE].map(sym);
    let [Some(base), Some(depth), Some(mesh), Some(command), Some(clumps), Some(ground)] = names else {
        crate::log("cullfix: skipped (this build's names are missing)");
        return;
    };
    DRAW_COMMAND.store(command, Relaxed);
    let _ = KINDS.set(Kinds { plants: clumps, ground });
    // SAFETY: whole-instruction prologues of functions with these signatures. Until the colour pass's is in, no pass becomes active.
    let hooked = unsafe {
        crate::host::hook_detour(mesh, PROLOGUE_DRAW_MESH, fn_addr(draw_mesh as DrawMeshFn), &ORIG_DRAW_MESH)
            .and_then(|_| crate::host::hook_detour(depth, PROLOGUE_DEPTH_PASS, fn_addr(depth_pass as BasePassFn), &ORIG_DEPTH_PASS))
            .and_then(|_| crate::host::hook_detour(base, PROLOGUE_BASE_PASS, fn_addr(base_pass as BasePassFn), &ORIG_BASE_PASS))
    };
    match hooked {
        Ok(_) => crate::log("cullfix: hooked the depth and colour passes"),
        Err(why) => crate::log(&format!("cullfix: skipped: {why}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_without_a_list_is_freed_and_a_queued_one_is_listed_once() {
        // No engine here: `KINDS` is unset, so every list fails and the pass must come free again.
        let pass = &passes()[1];
        for _ in 0..1000 {
            pass.state.store(QUEUED, Release);
            lister().unwrap().unpark();
            assert!(!settle(1));
            assert_eq!(pass.state.load(Acquire), FREE);
        }
    }

    #[test]
    fn the_shaders_read_what_is_written() {
        assert_eq!((size_of::<Slot>(), size_of::<boxes::Bounds>(), size_of::<View>()), (32, 32, 112));
        let test = include_str!("test.hlsl");
        assert!(test.contains(&format!("MAX_SLOTS = {MAX_SLOTS};")));
        const { assert!(MAX_SLOTS <= 1 << 16, "the slot number shares four bytes with the pass") };
    }

    #[test]
    fn the_compiled_shaders_are_these_sources() {
        let fnv = |text: &str| text.replace('\r', "").bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3));
        let made = [fnv(include_str!("tiles.hlsl")), fnv(include_str!("test.hlsl"))];
        assert_eq!(made, gpu::SOURCES, "recompile both .dxbc files (see the module's last lines), then set SOURCES to {made:#x?}");
    }
}
