//! Memory for the Linux scorer. The C library it is linked with has one lock for every thread, and the sessions, all decoded at once,
//! spent half their time waiting on it. Here each thread keeps the blocks it freed, by size, and only asks for more in big pieces.
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::UnsafeCell;
use std::ptr::null_mut;

/// Sizes up to 1 KiB in steps of 16 bytes, then doubling to 32 KiB; anything larger goes to the C library.
const SMALL: usize = 1024;
const CLASSES: usize = 64 + 5;
const LARGEST: usize = SMALL << 5;
const PIECE: usize = 256 * 1024;

struct Blocks {
    free: [*mut u8; CLASSES],
    next: *mut u8,
    left: usize,
}

thread_local! {
    static MINE: UnsafeCell<Blocks> = const { UnsafeCell::new(Blocks { free: [null_mut(); CLASSES], next: null_mut(), left: 0 }) };
}

/// Which list a size is kept in, and how big that list's blocks are.
fn class(size: usize) -> (usize, usize) {
    if size <= SMALL {
        let k = size.div_ceil(16).max(1);
        return (k - 1, k * 16);
    }
    let up = size.next_power_of_two();
    (64 + (up / SMALL).trailing_zeros() as usize - 1, up)
}

pub struct PerThread;

// SAFETY: a block is on one list or in one caller's hands, never both, and a list is only ever touched by its own thread. A block freed
// by another thread joins that thread's list. Blocks are 16-byte aligned; anything that asks for more goes to `System`, on the way in
// and, having the same layout, on the way out.
unsafe impl GlobalAlloc for PerThread {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if l.size() > LARGEST || l.align() > 16 {
            return unsafe { System.alloc(l) };
        }
        let (k, size) = class(l.size());
        MINE.with(|m| unsafe {
            let m = &mut *m.get();
            let head = m.free[k];
            if !head.is_null() {
                m.free[k] = *(head as *mut *mut u8);
                return head;
            }
            if m.left < size {
                let piece = System.alloc(Layout::from_size_align_unchecked(PIECE, 16));
                if piece.is_null() {
                    return piece;
                }
                (m.next, m.left) = (piece, PIECE);
            }
            let at = m.next;
            m.next = at.add(size);
            m.left -= size;
            at
        })
    }

    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if l.size() > LARGEST || l.align() > 16 {
            return unsafe { System.dealloc(p, l) };
        }
        let (k, _) = class(l.size());
        MINE.with(|m| unsafe {
            let m = &mut *m.get();
            *(p as *mut *mut u8) = m.free[k];
            m.free[k] = p;
        })
    }

    unsafe fn realloc(&self, p: *mut u8, l: Layout, to: usize) -> *mut u8 {
        let big = |n: usize| n > LARGEST || l.align() > 16;
        if big(l.size()) && big(to) {
            return unsafe { System.realloc(p, l, to) };
        }
        if !big(l.size()) && !big(to) && class(l.size()) == class(to) {
            return p;
        }
        unsafe {
            let new = self.alloc(Layout::from_size_align_unchecked(to, l.align()));
            if !new.is_null() {
                std::ptr::copy_nonoverlapping(p, new, l.size().min(to));
                self.dealloc(p, l);
            }
            new
        }
    }
}
