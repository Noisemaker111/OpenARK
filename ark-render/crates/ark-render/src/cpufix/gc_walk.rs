//! The garbage collector's two passes over every object, shared out over several cores.
//!
//! Every minute or so ARK marks all its objects, finds which are still in use, then looks at all of them again to retire
//! the rest. The game stands still meanwhile: 0.15 s in Jon's own play on Dec 21, three quarters of the sampled part in
//! the last pass alone, waiting for memory one object at a time. Both passes start by making a `FUObjectArray::TIterator`.
//! For those two callers this makes the whole pass here (`game_toolkit::objects`: same flags, same list, same calls)
//! and hands back a finished iterator, so the engine's loop has nothing left to do. Where the engine would stop on an
//! object, the iterator points at it and the engine's own loop carries on from there.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use game_toolkit::call::{fn_addr, transmute_addr};
use game_toolkit::objects::{self, Stop};
use game_toolkit::ptr::{DefaultUserAddr, GamePtr};

use crate::opt_registry::{self, ids};

const SYM_ITERATOR: &str = "??0TIterator@FUObjectArray@@QEAA@AEBV1@_N@Z";
/// push rbx; sub rsp,30h; mov rbx,rcx; mov dword ptr [rcx+8],0FFFFFFFFh
const PROLOGUE_ITERATOR: &[u8] = &[0x40, 0x53, 0x48, 0x83, 0xec, 0x30, 0x48, 0x8b, 0xd9, 0xc7, 0x41, 0x08, 0xff, 0xff, 0xff, 0xff];
const SYM_REACHABILITY: &str = "?PerformReachabilityAnalysis@FArchiveRealtimeGC@@QEAAXW4EObjectFlags@@_N@Z";
const SYM_COLLECT: &str = "?CollectGarbage@@YAXW4EObjectFlags@@_N@Z";
const SYM_ASSEMBLE: &str = "?AssembleReferenceTokenStream@UClass@@QEAAXXZ";
const SYM_COUNT: &str = "?GObjectCountDuringLastMarkPhase@@3HA";
/// Where each pass's call to the iterator returns to, and the code there: it reads the iterator back off the stack.
const MARK_RETURN: (usize, &[u8]) = (0x123, &[0x48, 0x8b, 0x5c, 0x24, 0x78, 0x48, 0x85, 0xdb]);
const SWEEP_RETURN: (usize, &[u8]) = (0x229, &[0x48, 0x8b, 0x5c, 0x24, 0x40, 0x48, 0x85, 0xdb]);

/// `FUObjectArray::TIterator`: the table, the entry's number, the entry.
mod iterator {
    pub const ARRAY: usize = 0x00;
    pub const INDEX: usize = 0x08;
    pub const CURRENT: usize = 0x10;
}
/// `BeginDestroy` in `UObject`'s vtable (`022fcdf9 call qword ptr [rax+80h]`).
const VT_BEGIN_DESTROY: usize = 0x80;

type IteratorFn = unsafe extern "system" fn(usize, usize, u8) -> usize;
type ObjectFn = unsafe extern "system" fn(usize);
static ORIG: AtomicUsize = AtomicUsize::new(0);
static AT_MARK: AtomicUsize = AtomicUsize::new(0);
static AT_SWEEP: AtomicUsize = AtomicUsize::new(0);
static ASSEMBLE: AtomicUsize = AtomicUsize::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);

/// Tells the two passes from every other user of the iterator by who called. The first pass keeps its list of roots in
/// r12, the flags that keep an object in r14d and "something is loading" in sil (`022fa511`, `022fa761`, `022fa5e6`).
#[unsafe(naked)]
unsafe extern "system" fn new_iterator() {
    core::arch::naked_asm!(
        "mov rax, qword ptr [rsp]",
        "cmp rax, qword ptr [rip + {at_mark}]",
        "je 2f",
        "cmp rax, qword ptr [rip + {at_sweep}]",
        "je {sweep}",
        "jmp qword ptr [rip + {orig}]",
        "2:",
        "mov rdx, r12",
        "mov r8d, r14d",
        "movzx r9d, sil",
        "jmp {mark}",
        at_mark = sym AT_MARK,
        at_sweep = sym AT_SWEEP,
        orig = sym ORIG,
        mark = sym mark,
        sweep = sym sweep,
    );
}

/// Every core but the ones the draw and submission threads are on: the game thread stands still until this is done.
fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 12))
}

/// The engine's own iterator, on its first object. `None` when there is none, or the opt is off.
unsafe fn first(it: usize) -> Option<(GamePtr<u8, DefaultUserAddr>, usize, i32)> {
    let original: IteratorFn = unsafe { transmute_addr(ORIG.load(Relaxed)) };
    unsafe { original(it, 0, 1) };
    let p = GamePtr::<u8, DefaultUserAddr>::new(it)?;
    let (array, index) = (p.read_at::<usize>(iterator::ARRAY)?, p.read_at::<i32>(iterator::INDEX)?);
    (opt_registry::is_enabled(ids::CPUFIX_GC_WALK) && p.read_at::<usize>(iterator::CURRENT)? != 0).then_some((p, array, index))
}

fn finish(p: GamePtr<u8, DefaultUserAddr>, stop: Option<Stop>, pass: &str, from: Instant) {
    let left = stop.unwrap_or(Stop { index: i32::MAX, item: 0 });
    p.write_at(iterator::INDEX, left.index);
    p.write_at(iterator::CURRENT, left.item);
    if let Some(s) = stop {
        crate::log(&format!("cpufix/gc: {pass} pass left object {} to the engine", s.index));
    }
    let ms = from.elapsed().as_secs_f64() * 1000.0;
    if ms > 5.0 {
        crate::log(&format!("cpufix/gc: {pass} pass over every object took {ms:.1} ms"));
    }
}

unsafe extern "system" fn mark(it: usize, roots: usize, keep: u32, loading: u8) -> usize {
    if let Some((p, array, index)) = unsafe { first(it) } {
        let from = Instant::now();
        let assemble: ObjectFn = unsafe { transmute_addr(ASSEMBLE.load(Relaxed)) };
        // SAFETY: the engine's own table, list and flags for this pass, on its thread.
        let (seen, stop) = unsafe { objects::mark(array, index, roots, keep, loading != 0, threads(), |class| assemble(class)) };
        if let Some(count) = GamePtr::<i32, DefaultUserAddr>::new(COUNT.load(Relaxed)) {
            count.write_at(0, count.read_at::<i32>(0).unwrap_or(0).wrapping_add(seen));
        }
        finish(p, stop, "first", from);
    }
    it
}

unsafe extern "system" fn sweep(it: usize) -> usize {
    if let Some((p, array, index)) = unsafe { first(it) } {
        let from = Instant::now();
        // SAFETY: as in the engine's loop: every object left unreachable is retired once, through its own vtable.
        let stop = unsafe {
            objects::sweep(array, index, threads(), |object| {
                if let Some(destroy) = GamePtr::<u8>::new(object).and_then(|o| o.vcall::<ObjectFn>(VT_BEGIN_DESTROY)) {
                    destroy(object);
                }
            })
        };
        finish(p, stop, "last", from);
    }
    it
}

pub(super) fn install(at: &dyn Fn(&str) -> Option<usize>) {
    let returns = |sym: &str, (offset, code): (usize, &[u8])| {
        let addr = at(sym)? + offset;
        let p = GamePtr::<u8>::new(addr)?;
        code.iter().enumerate().all(|(i, b)| p.read_at::<u8>(i) == Some(*b)).then_some(addr)
    };
    let (Some(addr), Some(mark_at), Some(sweep_at), Some(assemble), Some(count)) =
        (at(SYM_ITERATOR), returns(SYM_REACHABILITY, MARK_RETURN), returns(SYM_COLLECT, SWEEP_RETURN), at(SYM_ASSEMBLE), at(SYM_COUNT))
    else {
        crate::log("cpufix/gc: shared passes skipped (this build's collector looks different)");
        return;
    };
    AT_MARK.store(mark_at, Relaxed);
    AT_SWEEP.store(sweep_at, Relaxed);
    ASSEMBLE.store(assemble, Relaxed);
    COUNT.store(count, Relaxed);
    match unsafe { crate::host::hook_detour(addr, PROLOGUE_ITERATOR, fn_addr(new_iterator as unsafe extern "system" fn()), &ORIG) } {
        Ok(_) => crate::log("cpufix/gc: the two passes over every object are shared over several cores"),
        Err(e) => crate::log(&format!("cpufix/gc: shared passes skipped ({e})")),
    }
}
