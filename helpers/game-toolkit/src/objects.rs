//! Passes over the engine's table of every live object, shared out over several threads.
//!
//! The garbage collector looks at a flag in each of hundreds of thousands of objects, scattered over the
//! whole heap, one after the other on the game's main thread. Nearly all of that time is spent waiting for
//! memory, so asking earlier doesn't help (measured: 1.0 to 1.2 times) but looking from several cores does.
//! These passes leave exactly what the engine's own loops leave: the same flags, the same list in the same
//! order, and the same calls in the same order from the same thread.
//!
//! Anything the engine's own loop would stop on (a corrupt entry, a flag that must not be set) is not
//! handled here: the pass ends in front of that entry, so the engine's loop can carry on from it.

use std::ops::Range;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// `FUObjectArray::ObjObjects` (`FChunkedFixedUObjectArray` at +0x10), from the client PDB.
const CHUNKS: usize = 0x10;
const MAX: usize = 0x20;
const NUM: usize = 0x24;
const NUM_CHUNKS: usize = 0x2c;
/// `FUObjectItem`: the object pointer comes first.
const ITEM: usize = 0x10;
const PER_CHUNK_BITS: u32 = 16;

/// `UObjectBase`, from the client PDB.
const FLAGS: usize = 0x08;
const INDEX: usize = 0x0c;
const CLASS: usize = 0x10;

const ROOT: u32 = 1 << 7; // RF_RootSet
const UNREACHABLE: u32 = 1 << 8;
const PENDING_KILL: u32 = 1 << 14;
const DESTROY_BEGUN: u32 = 1 << 15;
const NO_COLLECT: u32 = 1 << 22;
const LOADING: u32 = 0x80_0800; // RF_AsyncLoading | RF_AsyncLoadingRef

/// Entries one thread takes at a time.
const SHARE: i32 = 4096;

/// Where a pass ended early: the entry the engine's own loop has to look at next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stop {
    pub index: i32,
    pub item: usize,
}

#[inline(always)]
unsafe fn get<T: Copy>(addr: usize) -> T {
    // SAFETY: delegated to the passes' contracts.
    unsafe { (addr as *const T).read() }
}

#[inline(always)]
unsafe fn put<T: Copy>(addr: usize, value: T) {
    // SAFETY: delegated to the passes' contracts.
    unsafe { (addr as *mut T).write(value) }
}

/// The table entry for `index`, or `None` where the engine would assert.
#[inline(always)]
unsafe fn item_at(array: usize, index: i32) -> Option<usize> {
    unsafe {
        let chunk = index >> PER_CHUNK_BITS;
        if index < 0 || index >= get::<i32>(array + MAX) || chunk >= get::<i32>(array + NUM_CHUNKS) {
            return None;
        }
        let items: usize = get(get::<usize>(array + CHUNKS) + chunk as usize * 8);
        (items != 0).then(|| items + (index as usize & ((1 << PER_CHUNK_BITS) - 1)) * ITEM)
    }
}

/// The object in entry `index` (0 when it is empty), or where to stop.
#[inline(always)]
unsafe fn object_at(array: usize, index: i32) -> Result<usize, Stop> {
    unsafe { item_at(array, index).map(|item| get(item)).ok_or(Stop { index, item: 0 }) }
}

/// Runs `work` over `range` in shares, on this thread and up to `threads - 1` more; the results come in table order.
/// Every thread takes the next share when it is ready for one, so a busy machine only means this thread does more itself.
fn shared<T: Send>(range: Range<i32>, threads: usize, work: impl Fn(Range<i32>) -> T + Sync) -> Vec<T> {
    let shares = (range.end.saturating_sub(range.start).max(0) as usize).div_ceil(SHARE as usize);
    let (next, done) = (AtomicUsize::new(0), Mutex::new(Vec::with_capacity(shares)));
    let run = || loop {
        let k = next.fetch_add(1, Ordering::Relaxed);
        if k >= shares {
            break;
        }
        let from = range.start + k as i32 * SHARE;
        let got = work(from..range.end.min(from.saturating_add(SHARE)));
        done.lock().unwrap_or_else(|e| e.into_inner()).push((k, got));
    };
    std::thread::scope(|s| {
        for _ in 1..threads.min(shares) {
            // No thread to be had: the others do its part.
            let _ = std::thread::Builder::new().spawn_scoped(s, run);
        }
        run();
    });
    let mut done = done.into_inner().unwrap_or_else(|e| e.into_inner());
    done.sort_unstable_by_key(|(k, _)| *k);
    done.into_iter().map(|(_, got)| got).collect()
}

/// `TArray<UObject*>`: data, count, room.
const LIST_NUM: usize = 0x08;
const LIST_MAX: usize = 0x0c;
/// `UStruct`/`UClass`, from the engine's own reads (`022fa780..022fa7b3`).
const CLASS_IS_CLASS: usize = 0xa8;
const IS_CLASS: u8 = 1 << 5;
const CLASS_FLAGS: usize = 0xa0;
const TOKENS_READY: u32 = 1 << 22;

/// What one share of the first pass found, up to where it stopped.
#[derive(Default)]
struct Marked {
    seen: i32,
    roots: Vec<usize>,
    classes: Vec<usize>,
    stop: Option<Stop>,
    marked: Vec<usize>,
}

unsafe fn mark_share(array: usize, range: Range<i32>, keep: u32, loading: bool) -> Marked {
    let mut out = Marked::default();
    for index in range {
        let object = match unsafe { object_at(array, index) } {
            Ok(0) => continue,
            Ok(object) => object,
            Err(stop) => {
                out.stop = Some(stop);
                break;
            }
        };
        let flags: u32 = unsafe { get(object + FLAGS) };
        if flags & UNREACHABLE != 0 || (!loading && flags & LOADING != 0) || flags & (NO_COLLECT | ROOT | PENDING_KILL) == ROOT | PENDING_KILL {
            out.stop = Some(Stop { index, item: unsafe { item_at(array, index) }.unwrap_or(0) });
            break;
        }
        out.seen += 1;
        if flags & NO_COLLECT == 0 {
            if flags & (ROOT | LOADING) == 0 && (flags & keep == 0 || flags & PENDING_KILL != 0) {
                unsafe { put(object + FLAGS, flags | UNREACHABLE) };
                out.marked.push(object);
            } else {
                out.roots.push(object);
            }
        }
        let class: usize = unsafe { get(object + CLASS) };
        if unsafe { get::<u8>(class + CLASS_IS_CLASS) } & IS_CLASS != 0 && unsafe { get::<u32>(object + CLASS_FLAGS) } & TOKENS_READY == 0 {
            out.classes.push(object);
        }
    }
    out
}

/// The collector's first pass (`FArchiveRealtimeGC::PerformReachabilityAnalysis`): marks every object that may go as
/// unreachable, and appends the ones that must stay to `roots`, which has room for all of them. Returns how many objects
/// it looked at and where it stopped, if it did.
///
/// # Safety
/// The engine's own table and list, with the values its loop uses, on the game thread; `assemble` is
/// `UClass::AssembleReferenceTokenStream`.
pub unsafe fn mark(array: usize, from: i32, roots: usize, keep: u32, loading: bool, threads: usize, mut assemble: impl FnMut(usize)) -> (i32, Option<Stop>) {
    let end = unsafe { get::<i32>(array + NUM) };
    let (mut seen, mut stop) = (0, None);
    for share in shared(from..end, threads, |range| unsafe { mark_share(array, range, keep, loading) }) {
        if stop.is_some() {
            // Past the entry the engine has to look at: as if this share had never run.
            for object in share.marked {
                unsafe { put(object + FLAGS, get::<u32>(object + FLAGS) & !UNREACHABLE) };
            }
            continue;
        }
        seen += share.seen;
        unsafe {
            let num: i32 = get(roots + LIST_NUM);
            let room = get::<i32>(roots + LIST_MAX) as usize;
            assert!(num as usize + share.roots.len() <= room, "the engine makes room for every object");
            std::ptr::copy_nonoverlapping(share.roots.as_ptr(), (get::<usize>(roots) as *mut usize).add(num as usize), share.roots.len());
            put(roots + LIST_NUM, num + share.roots.len() as i32);
        }
        for class in share.classes {
            // Preparing one class prepares the classes it is built on.
            if unsafe { get::<u32>(class + CLASS_FLAGS) } & TOKENS_READY == 0 {
                assemble(class);
            }
        }
        stop = share.stop;
    }
    (seen, stop)
}

/// The collector's last pass (`CollectGarbage`): `begin_destroy(object)` once for every object left unreachable, on this
/// thread. Only the search for them is shared out; each is looked at again when its turn comes.
///
/// # Safety
/// As for [`mark`]; `begin_destroy` is the object's own virtual `BeginDestroy`.
pub unsafe fn sweep(array: usize, from: i32, threads: usize, mut begin_destroy: impl FnMut(usize)) -> Option<Stop> {
    let unreachable = |object: usize| object != 0 && unsafe { get::<u32>(object + FLAGS) } & UNREACHABLE != 0;
    let mut from = from;
    // Retiring an object may add others: they come after everything already in the table.
    loop {
        let end = unsafe { get::<i32>(array + NUM) };
        if from >= end {
            return None;
        }
        let found = shared(from..end, threads, |range| {
            range.filter(|&i| unsafe { object_at(array, i) }.map_or(true, unreachable)).collect::<Vec<i32>>()
        });
        for index in found.into_iter().flatten() {
            let Some(item) = (unsafe { item_at(array, index) }) else { return Some(Stop { index, item: 0 }) };
            let object: usize = unsafe { get(item) };
            if !unreachable(object) {
                continue;
            }
            // `IsValidLowLevel`: it has a class, and the table entry it names is this one.
            if unsafe { get::<usize>(object + CLASS) == 0 || get::<i32>(object + INDEX) != index } {
                return Some(Stop { index, item });
            }
            let flags: u32 = unsafe { get(object + FLAGS) };
            if flags & DESTROY_BEGUN == 0 {
                unsafe { put(object + FLAGS, flags | DESTROY_BEGUN) };
                begin_destroy(object);
            }
        }
        from = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Objects as the engine lays them out, in a table of 65,536-entry chunks.
    struct World {
        objects: Vec<Box<[u64; 24]>>,
        chunks: Vec<Vec<[usize; 2]>>,
        chunk_list: Vec<usize>,
        array: Box<[u64; 12]>,
        roots: Vec<usize>,
        list: Box<[u64; 2]>,
    }

    impl World {
        /// `flags[i]` is `None` for an empty entry. Every fifth object is a class whose tokens are not ready.
        fn new(flags: &[Option<u32>]) -> World {
            let n = flags.len();
            let mut objects: Vec<Box<[u64; 24]>> = (0..n + 2).map(|_| Box::new([0u64; 24])).collect();
            let at = |o: &[u64; 24]| o.as_ptr() as usize;
            // The last two are the class of classes and the class of everything else.
            let (meta, plain) = (at(&objects[n]), at(&objects[n + 1]));
            objects[n][CLASS_IS_CLASS / 8] = IS_CLASS as u64;
            let mut chunks = vec![vec![[0usize; 2]; 1 << PER_CHUNK_BITS]; (n >> PER_CHUNK_BITS) + 1];
            for (i, f) in flags.iter().enumerate() {
                let Some(f) = f else { continue };
                objects[i][FLAGS / 8] = *f as u64 | (i as u64) << 32;
                objects[i][CLASS / 8] = if i % 5 == 0 { meta } else { plain } as u64;
                chunks[i >> PER_CHUNK_BITS][i & 0xffff][0] = at(&objects[i]);
            }
            let chunk_list: Vec<usize> = chunks.iter().map(|c| c.as_ptr() as usize).collect();
            let mut array = Box::new([0u64; 12]);
            array[CHUNKS / 8] = chunk_list.as_ptr() as u64;
            array[MAX / 8] = (chunks.len() as u64) << PER_CHUNK_BITS | (n as u64) << 32;
            array[NUM_CHUNKS / 8] = (chunks.len() as u64) << 32;
            let roots = vec![0usize; n + 2];
            let list = Box::new([roots.as_ptr() as u64, (n as u64 + 2) << 32]);
            World { objects, chunks, chunk_list, array, roots, list }
        }
        fn array(&self) -> usize {
            self.array.as_ptr() as usize
        }
        fn list(&self) -> usize {
            self.list.as_ptr() as usize
        }
        fn flags(&self, i: usize) -> u32 {
            unsafe { get(self.objects[i].as_ptr() as usize + FLAGS) }
        }
        fn index_of(&self, object: usize) -> usize {
            self.objects.iter().position(|o| o.as_ptr() as usize == object).unwrap()
        }
        fn rooted(&self) -> Vec<usize> {
            let n = unsafe { get::<i32>(self.list() + LIST_NUM) } as usize;
            unsafe { std::slice::from_raw_parts(self.roots.as_ptr(), n) }.iter().map(|&o| self.index_of(o)).collect()
        }
        fn ready(&self, object: usize) {
            unsafe { put(object + CLASS_FLAGS, TOKENS_READY) };
        }
    }

    /// The engine's first pass, branch for branch (`022fa560..022fa7d5`): the new flags, and whether the object is listed.
    fn stock_mark(flags: u32, keep: u32) -> (u32, bool) {
        if flags >> 0x16 & 1 != 0 {
            return (flags, false);
        }
        if flags >> 7 & 1 == 0 && flags & 0x80_0800 == 0 && (keep & flags == 0 || flags >> 0xe & 1 != 0) {
            return (flags | 0x100, false);
        }
        (flags, true)
    }

    /// A repeatable mix of every flag the passes look at.
    fn mixed(n: usize, bits: &[u32]) -> Vec<Option<u32>> {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        (0..n)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed % 11 != 0).then(|| bits.iter().enumerate().filter(|(k, _)| seed >> (8 + 3 * k) & 7 == 0).map(|(_, b)| b).sum())
            })
            .collect()
    }

    const KEEP: u32 = 0x3;

    #[test]
    fn first_pass_does_what_the_engine_does() {
        // Across a chunk edge, and with loading going on so its flags may be set.
        let flags: Vec<_> = mixed(70_000, &[1, 2, 0x40, ROOT, PENDING_KILL, NO_COLLECT, 0x800, 0x80_0000])
            .into_iter()
            .map(|f| f.map(|f| if f & ROOT != 0 { f & !PENDING_KILL } else { f }))
            .collect();
        let w = World::new(&flags);
        let mut assembled = Vec::new();
        let (seen, stop) = unsafe {
            mark(w.array(), 0, w.list(), KEEP, true, 4, |o| {
                w.ready(o);
                assembled.push(o)
            })
        };
        assert_eq!(stop, None);
        assert_eq!(seen as usize, flags.iter().flatten().count());
        let mut listed = Vec::new();
        for (i, f) in flags.iter().enumerate() {
            let Some(f) = f else { continue };
            let (after, keep) = stock_mark(*f, KEEP);
            assert_eq!(w.flags(i), after, "object {i}, flags {f:#x}");
            if keep {
                listed.push(w.objects[i].as_ptr() as usize);
            }
        }
        assert!(!listed.is_empty());
        assert_eq!(unsafe { get::<i32>(w.list() + LIST_NUM) } as usize, listed.len());
        assert!(listed.iter().enumerate().all(|(k, o)| unsafe { get::<usize>(w.roots.as_ptr() as usize + k * 8) } == *o), "same order");
        let classes: Vec<usize> = (0..flags.len()).step_by(5).filter(|&i| flags[i].is_some()).map(|i| w.objects[i].as_ptr() as usize).collect();
        assert_eq!(assembled, classes);
    }

    #[test]
    fn first_pass_leaves_what_the_engine_would_stop_on() {
        for (bad, loading) in [(UNREACHABLE, true), (0x800, false), (ROOT | PENDING_KILL, true)] {
            let w = World::new(&[Some(0), Some(ROOT), Some(bad), Some(0)]);
            let (seen, stop) = unsafe { mark(w.array(), 0, w.list(), KEEP, loading, 4, |o| w.ready(o)) };
            let item = w.chunks[0][2].as_ptr() as usize;
            assert_eq!((seen, stop), (2, Some(Stop { index: 2, item })), "{bad:#x}");
            assert_eq!((w.flags(2), w.flags(3)), (bad, 0), "untouched from there on");
            assert_eq!(w.rooted(), [1]);
        }
    }

    #[test]
    fn a_stop_in_one_share_undoes_the_later_ones() {
        let bad = SHARE as usize + 5;
        let flags: Vec<_> = (0..SHARE as usize * 4).map(|i| Some(if i == bad { UNREACHABLE } else if i % 9 == 0 { ROOT } else { 0 })).collect();
        let w = World::new(&flags);
        let (seen, stop) = unsafe { mark(w.array(), 0, w.list(), KEEP, true, 4, |o| w.ready(o)) };
        assert_eq!((seen as usize, stop.map(|s| s.index as usize)), (bad, Some(bad)));
        for (i, f) in flags.iter().enumerate() {
            let f = f.unwrap();
            assert_eq!(w.flags(i), if i < bad { stock_mark(f, KEEP).0 } else { f }, "object {i}");
        }
        assert_eq!(unsafe { get::<i32>(w.list() + LIST_NUM) } as usize, (0..bad).filter(|i| i % 9 == 0).count());
    }

    #[test]
    fn last_pass_destroys_each_unreachable_object_once_in_order() {
        let flags = mixed(70_000, &[1, UNREACHABLE, DESTROY_BEGUN]);
        let w = World::new(&flags);
        let mut gone = Vec::new();
        assert_eq!(unsafe { sweep(w.array(), 3, 4, |o| gone.push(o)) }, None);
        let want: Vec<usize> = (3..flags.len())
            .filter(|&i| flags[i].is_some_and(|f| f & (UNREACHABLE | DESTROY_BEGUN) == UNREACHABLE))
            .map(|i| w.objects[i].as_ptr() as usize)
            .collect();
        assert!(!want.is_empty());
        assert_eq!(gone, want);
        for (i, f) in flags.iter().enumerate().skip(3) {
            let Some(f) = f else { continue };
            let after = if f & UNREACHABLE != 0 { f | DESTROY_BEGUN } else { *f };
            assert_eq!(w.flags(i), after);
        }
    }

    #[test]
    fn last_pass_leaves_an_object_the_engine_calls_invalid() {
        let mut w = World::new(&[Some(0), Some(UNREACHABLE), Some(UNREACHABLE)]);
        w.objects[2][FLAGS / 8] = UNREACHABLE as u64 | 7 << 32; // names another entry
        let mut gone = 0;
        let stop = unsafe { sweep(w.array(), 0, 4, |_| gone += 1) };
        assert_eq!((gone, stop), (1, Some(Stop { index: 2, item: w.chunks[0][2].as_ptr() as usize })));
    }

    #[test]
    fn objects_added_during_the_walk_are_seen() {
        let w = World::new(&[Some(UNREACHABLE), Some(UNREACHABLE), Some(UNREACHABLE)]);
        let num = w.array() + NUM;
        unsafe { put(num, 2i32) };
        let mut gone = 0;
        let stop = unsafe {
            sweep(w.array(), 0, 4, |_| {
                gone += 1;
                put(num, 3i32);
            })
        };
        assert_eq!((gone, stop), (3, None));
        assert_eq!(w.chunk_list.len(), 1);
    }
}
